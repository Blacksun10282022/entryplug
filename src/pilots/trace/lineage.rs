//! Keep the immediate Claude edge as well as the resolved owner. Both live in
//! the source cursor transaction. No native UUID or transcript enters this table.
use super::{parse, safe_id, sources, Archive, Cursor, Fallible};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub(super) fn prepare(db:&Connection,dry:bool)->Fallible<()> {
    // The preview's main database is opened SQLITE_OPEN_READ_ONLY. Shadow just
    // the links with a disposable table so both paths run the same graph logic.
    let scope=if dry {db.execute_batch("PRAGMA query_only=OFF")?;"temp"} else {"main"};
    db.execute_batch(&format!("CREATE TABLE IF NOT EXISTS {scope}.trace_links(
        source BLOB,node BLOB,segment INTEGER,owner BLOB,kind TEXT NOT NULL,
        parent BLOB,reply TEXT,phase TEXT,PRIMARY KEY(source,node)) WITHOUT ROWID;
        CREATE INDEX IF NOT EXISTS {scope}.trace_parent ON trace_links(source,segment,parent);"))?;
    Ok(())
}

pub(super) struct Links(pub Vec<u8>);
fn digest(id:&str)->Option<[u8;32]>{(!id.is_empty()).then(||Sha256::digest(id).into())}
impl Links {
    pub fn begin(&self,a:&Archive,same:bool,segment:u64)->Fallible<()> {
        if a.dry {a.db.execute("DELETE FROM temp.trace_links",[])?;}
        else if !same {a.db.execute("DELETE FROM trace_links WHERE source=?",[&self.0])?;}
        if same && a.dry {
            a.db.execute("INSERT INTO temp.trace_links SELECT * FROM main.trace_links WHERE source=? AND segment=?",
                params![self.0,segment])?;
        }
        Ok(())
    }
    fn save(&self,a:&mut Archive,c:&mut Cursor,uuid:&str,parent:Option<[u8;32]>,mut kind:&str,owner:&str)->Fallible<()> {
        let mut replies=std::mem::take(&mut c.reply);
        let primary=replies.iter().rposition(|(id,_)|id==&c.parent).or_else(||replies.len().checked_sub(1));
        let (reply,phase)=primary.map(|i|replies.swap_remove(i)).unzip();
        let Some(node)=digest(uuid).or_else(||reply.as_ref().map(|r|Sha256::digest(format!("reply\0{r}")).into())) else{return Ok(())};
        let mut owner=hex::decode(owner)?;
        let key=params![self.0,c.segment,node];
        let previous=a.db.prepare_cached("SELECT parent,kind,owner FROM trace_links WHERE source=? AND segment=? AND node=?")?
            .query_row(key,|r|Ok((r.get::<_,Option<[u8;32]>>(0)?,r.get::<_,String>(1)?,r.get::<_,Vec<u8>>(2)?))).optional()?;
        let conflict=previous.is_some();
        if let Some((prior_parent,prior_kind,prior_owner))=previous {
            if prior_parent==parent && prior_kind==kind && prior_owner==owner && reply.is_none() {return Ok(())}
            // Child evidence stays sticky; other conflicts never elect a winner.
            kind=if prior_kind=="child" || kind=="child" {"child"} else {"ambiguous"};owner.clear();
            a.db.execute("UPDATE trace_links SET parent=NULL,reply=coalesce(reply,?),phase=coalesce(phase,?)
                WHERE source=? AND segment=? AND node=?",params![reply,phase,self.0,c.segment,node])?;
        } else {
            a.db.prepare_cached("INSERT OR REPLACE INTO trace_links VALUES(?,?,?,?,?,?,?,?)")?
                .execute(params![self.0,node,c.segment,owner,kind,parent,reply,phase])?;
        }
        let propagate=kind!="pending" && (conflict || a.db.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM trace_links WHERE source=? AND segment=? AND parent=?)")?
            .query_row(key,|r|r.get::<_,bool>(0))?);
        for (extra,p) in replies {
            let part:[u8;32]=Sha256::digest(format!("part\0{}\0{extra}",c.segment)).into();
            a.db.prepare_cached("INSERT OR REPLACE INTO trace_links VALUES(?,?,?,?,?,?,?,?)")?
                .execute(params![self.0,part,c.segment,owner,kind,node,extra,if p=="root"{"part"}else{p}])?;
        }
        if kind=="ambiguous" && c.active_node==Some(node) {c.begin(String::new());}
        if !propagate {return Ok(())}
        // CROSS JOIN makes each step start at the frontier, then probe the
        // reverse index. UNION bounds cycles. Update by primary key, never
        // rescan a whole segment for a late edge. A prompt owns a new turn,
        // but cannot grant itself permission to escape a child transcript.
        let mut q=a.db.prepare_cached("WITH RECURSIVE affected(node) AS (
            SELECT ?3 UNION SELECT t.node FROM affected a CROSS JOIN trace_links t INDEXED BY trace_parent
              ON t.source=?1 AND t.segment=?2 AND t.parent=a.node AND (?5='child' OR t.phase IS NOT 'root'))
            UPDATE trace_links SET owner=?4,kind=?5 WHERE (source,node) IN (SELECT ?1,node FROM affected)
            RETURNING reply,phase")?;
        let mut rows=q.query(params![self.0,c.segment,node,owner,kind])?;
        while let Some(r)=rows.next()? {
            let Some(id)=r.get::<_,Option<String>>(0)? else{continue};
            if kind=="child" && id==c.parent {
                let (prompt,job,node)=a.db.prepare_cached("SELECT reply,l.kind='automation',node FROM trace_links l
                    JOIN messages m ON m.id=l.reply WHERE l.source=? AND l.segment=? AND l.phase='root'
                    AND l.kind IN ('prompt','automation') ORDER BY m.ordinal DESC LIMIT 1")?
                    .query_row(params![self.0,c.segment],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?.unwrap_or_default();
                c.set_owner(&(prompt,job));c.active_node=node;
            }
            if a.dry {continue}
            if kind=="child" {
                let n=a.db.prepare_cached("DELETE FROM messages WHERE id=? AND session=? AND pilot='claude-code'")?
                    .execute(params![id,c.session])?;
                if n>0 {c.mode=None;}
                c.seen=c.seen.saturating_sub(n);a.coverage.children+=n;
            } else {
                let phase=match kind {"prompt"=>r.get::<_,String>(1)?,"automation"=>"automation".into(),_=>"unattributed".into()};
                a.db.prepare_cached("UPDATE messages SET parent_id=?1,turn_id=?1,kind=?2
                    WHERE id=?3 AND session=?4 AND pilot='claude-code' AND role='assistant'")?
                    .execute(params![hex::encode(&owner),phase,id,c.session])?;
            }
        }
        Ok(())
    }
    pub fn consume(&self,a:&mut Archive,c:&mut Cursor,v:&Value,locator:&str,root:&str,trusted:&mut bool)->Fallible<()> {
        let uuid=parse::field(v,"uuid");
        let parent=digest(parse::field(v,"parentUuid"));
        let explicit=v.get("parentUuid").is_some_and(|p|!p.is_null() && p!="");
        let (mut owner,kind)=if let Some(node)=parent {
            a.db.prepare_cached("SELECT lower(hex(owner)),kind FROM trace_links WHERE source=? AND segment=? AND node=?")?
                .query_row(params![self.0,c.segment,node],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?.unwrap_or_default()
        } else {Default::default()};
        // An interleaved child must not change its parent's workspace or active turn.
        let child=parse::is_child(v);
        if child || kind=="child" {
            a.coverage.children+=1;
            return self.save(a,c,uuid,if child{None}else{parent},"child","")
        }
        let cwd=parse::field(v,"cwd");
        let id=parse::field(v,"sessionId");
        let switched=!id.is_empty() && safe_id(id)!=c.session;
        if !switched {
            if let Some(node)=digest(uuid) {
                if a.db.prepare_cached("SELECT EXISTS(SELECT 1 FROM trace_links WHERE source=? AND segment=? AND node=? AND kind='child')")?
                    .query_row(params![self.0,c.segment,node],|r|r.get::<_,bool>(0))? {
                    a.coverage.children+=1;return Ok(())
                }
            }
        }
        if cwd.is_empty() && kind=="outside" {return self.save(a,c,uuid,None,"outside","")}
        let was=*trusted;
        *trusted=root.is_empty() || if cwd.is_empty() {*trusted && !switched} else {sources::norm(cwd)==root};
        if !*trusted || switched {
            if was && c.seen>0 && !root.is_empty(){super::scope::marker(a,c,"claude-code",locator,"","")?;}
            c.begin(String::new());c.segment=c.line;owner.clear();
            if !*trusted {return self.save(a,c,uuid,None,"outside","")}
            if switched {c.mode=None;}
            c.session=safe_id(id);
        }
        let active=(c.parent.clone(),c.automated_parent);
        if explicit && owner.is_empty() && v["type"]=="user" && cwd.is_empty() {
            // Retain opaque tool-result links but never authorize a prompt with a missing parent.
            if !v["message"]["content"].as_array().is_some_and(|xs|xs.iter().all(|x|x["type"]=="tool_result")) {
                c.gaps+=1;return Ok(())
            }
        }
        let incoming=if explicit {(owner,kind=="automation" && !switched)} else {active.clone()};
        c.set_owner(&incoming);
        c.reply.clear();
        parse::consume(a,"claude-code",c,v,locator)?;
        if c.reply.iter().any(|p|p.1=="ambiguous") {
            c.reply.retain(|p|p.1!="ambiguous");
            if v["type"]=="assistant" {c.set_owner(&active);} else {c.begin(String::new());}
            return self.save(a,c,uuid,None,"ambiguous","")
        }
        // A standalone quotation cuts the owner chain. Paired annotations
        // still own a turn and retain their original quote as a separate part.
        let quote_only=matches!(c.reply.as_slice(),[(_,"part")]);
        if quote_only {
            c.begin(String::new());
            c.reply[0].1="root";
        }
        let inherited=!quote_only && c.parent==incoming.0;
        let edge=if switched {None} else if inherited && !explicit {c.active_node} else {parent};
        if !inherited {c.active_node=digest(uuid);}
        let state=if c.parent.is_empty() {"pending"} else if c.automated_parent {"automation"} else {"prompt"};
        let keep=c.active_node;
        self.save(a,c,uuid,edge,state,&c.parent.clone())?;
        if inherited && (keep.is_none() || c.active_node==keep) {c.set_owner(&active);}
        Ok(())
    }
}
impl Cursor {
    fn set_owner(&mut self, owner:&(String,bool)) {
        self.parent.clone_from(&owner.0);
        self.turn.clone_from(&owner.0);
        self.automated_parent=owner.1;
    }
}
