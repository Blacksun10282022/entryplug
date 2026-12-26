//! Flatten Claude edges to their owning prompt while the source is read in order.
//! Only digests are persisted, in the same transaction as the offset and messages.
use super::{parse, safe_id, sources, Archive, Cursor, Fallible};
use rusqlite::{params, OptionalExtension};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

#[derive(Clone)]
enum Link { Child, Outside, Prompt(String,bool) }
pub(super) struct Links {
    source: Vec<u8>,
    resumed: bool,
    preview: HashMap<[u8;32],(u64,Link)>,
}
impl Links {
    pub fn new(key:&str) -> Fallible<Self> {
        Ok(Self{source:hex::decode(key)?, resumed:true, preview:HashMap::new()})
    }
    pub fn reset(&mut self, a:&Archive) -> Fallible<()> {
        self.resumed=false;
        self.preview.clear();
        if !a.dry {a.db.prepare_cached("DELETE FROM trace_links WHERE source=?")?.execute([&self.source])?;}
        Ok(())
    }
    fn lookup(&self, a:&Archive, uuid:&str, segment:u64) -> Fallible<Option<Link>> {
        if uuid.is_empty(){return Ok(None)}
        let node:[u8;32]=Sha256::digest(uuid).into();
        if a.dry {
            if let Some((at,link))=self.preview.get(&node){
                return Ok((*at==segment || !matches!(link,Link::Prompt(..))).then(||link.clone()))
            }
            if !self.resumed{return Ok(None)}
        }
        Ok(a.db.prepare_cached("SELECT owner,kind FROM trace_links WHERE source=? AND node=? AND (segment=? OR owner IS NULL)")?
            .query_row(params![self.source,node,segment],|r|{
                Ok(match r.get::<_,String>(1)?.as_str() {
                    "child"=>Link::Child, "outside"=>Link::Outside,
                    kind=>Link::Prompt(hex::encode(r.get::<_,Vec<u8>>(0)?),kind=="automation"),
                })
            }).optional()?)
    }
    fn save(&mut self, a:&Archive, uuid:&str, segment:u64, link:Link) -> Fallible<()> {
        if uuid.is_empty(){return Ok(())}
        let node:[u8;32]=Sha256::digest(uuid).into();
        if a.dry {self.preview.insert(node,(segment,link));return Ok(())}
        let (owner,kind)=match link {
            Link::Child=>(None,"child"), Link::Outside=>(None,"outside"),
            Link::Prompt(id,job)=>(Some(hex::decode(id)?),if job {"automation"}else{"prompt"}),
        };
        a.db.prepare_cached("INSERT OR REPLACE INTO trace_links VALUES(?,?,?,?,?)")?
            .execute(params![self.source,node,segment,owner,kind])?;
        Ok(())
    }
    pub fn consume(&mut self, a:&mut Archive, c:&mut Cursor, v:&Value, locator:&str, root:&str, trusted:&mut bool) -> Fallible<()> {
        let uuid=parse::field(v,"uuid");
        let parent=parse::field(v,"parentUuid");
        let mut edge=self.lookup(a,parent,c.segment)?;
        // An interleaved child must not change its parent's workspace or active turn.
        if parse::is_child(v) || matches!(edge,Some(Link::Child)) {
            a.coverage.children+=1;
            return self.save(a,uuid,c.segment,Link::Child)
        }
        let cwd=parse::field(v,"cwd");
        let id=parse::field(v,"sessionId");
        let switched=!id.is_empty() && safe_id(id)!=c.session;
        if cwd.is_empty() && matches!(edge,Some(Link::Outside)) {
            return self.save(a,uuid,c.segment,Link::Outside)
        }
        *trusted=root.is_empty() || if cwd.is_empty() {*trusted && !switched} else {sources::norm(cwd)==root};
        if !*trusted || switched {
            c.begin(String::new());c.segment=c.line;edge=None;
            if !*trusted {return self.save(a,uuid,c.segment,Link::Outside)}
            c.session=safe_id(id);
        }
        let active=(c.parent.clone(),c.automated_parent);
        let incoming=if v.get("parentUuid").is_none_or(|p|p.is_null() || p=="") {active.clone()}
            else if let Some(Link::Prompt(id,job))=edge {(id,job)}
            else {
                // A root-confirmed prompt can begin a new branch. Without
                // workspace evidence, an unknown predecessor cannot vouch for it.
                // Only dropped inputs are gaps. Detached replies remain addressable.
                if v["type"]=="user" && cwd.is_empty(){c.gaps+=1;return Ok(())}
                (String::new(),false)
            };
        // Claude assigns one turn per prompt, including automation. Tool
        // results and assistant continuations inherit it without opening one.
        c.set_owner(&incoming);
        parse::consume(a,"claude-code",c,v,locator)?;
        self.save(a,uuid,c.segment,Link::Prompt(c.parent.clone(),c.automated_parent))?;
        if c.parent==incoming.0 {c.set_owner(&active);}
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
