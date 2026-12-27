//! Native discovery uses canonical project metadata, never a substring of message text.
use super::{files, parse, safe_id, scope, util, Archive, Cursor, Fallible};
use files::Session;
use chrono::{DateTime,Utc};
use rusqlite::{Connection,OpenFlags,OptionalExtension};
use serde_json::{json,Value};
use std::collections::HashSet;
use std::fs;
use std::path::{Path,PathBuf};

pub(super) fn norm(s:&str)->String {
    let mut s=s.replace('\\',"/");
    if let Some(uri)=s.strip_prefix("file://"){
        let mut bytes=Vec::new();
        let mut i=0;
        while i<uri.len(){
            if let Some(n)=uri.get(i..i+3).filter(|p|p.starts_with('%')).and_then(|p|u8::from_str_radix(&p[1..],16).ok()){
                bytes.push(n);i+=3;
            }else{bytes.push(uri.as_bytes()[i]);i+=1;}
        }
        s=String::from_utf8_lossy(&bytes).into_owned();
        if s.as_bytes().get(2)==Some(&b':') && s.starts_with('/') {s.remove(0);}
    }
    let p=s.trim_start_matches("//?/").trim_end_matches('/');
    if p.is_empty() && s.starts_with('/') {return "/".into()}
    if cfg!(windows) || p.as_bytes().get(1)==Some(&b':'){p.to_lowercase()} else {p.to_string()}
}

fn native_db(path:&Path)->Fallible<Connection>{
    let db=Connection::open_with_flags(path,OpenFlags::SQLITE_OPEN_READ_ONLY|OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    // Acquire the snapshot here so a locked optional catalog falls back to
    // workspace-verified native transcripts before the first schema query.
    db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; PRAGMA busy_timeout=250; BEGIN; SELECT 1 FROM sqlite_schema LIMIT 1")?;
    Ok(db)
}
fn column(db:&Connection,table:&str,name:&str,or:&str)->Fallible<String>{
    let q=db.prepare(&format!("SELECT * FROM {table} LIMIT 0"))?;
    Ok(if q.column_names().contains(&name) {name} else {or}.into())
}

fn list(dir:&Path)->Vec<PathBuf>{
    let mut files=fs::read_dir(dir).into_iter().flatten().flatten()
        .filter(|e|e.file_type().is_ok_and(|t|!t.is_symlink())).map(|e|e.path()).collect::<Vec<_>>();
    files.sort();files
}
fn jsonl(dir:&Path,depth:u8,out:&mut Vec<PathBuf>){
    for f in list(dir){
        if f.extension().is_some_and(|e|e=="jsonl") && f.is_file() {out.push(f)}
        else if depth>1 && f.is_dir(){jsonl(&f,depth-1,out)}
    }
}

pub(super) fn native(a:&mut Archive<'_>,pilot:&str,root:&str)->Fallible<()>{
    let home=util::home_dir();
    match pilot{
        "claude-code"=>{
            let base=std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(||home.join(".claude"));
            let slug=root.replace([':', '/'],"-");
            let sanitized=root.chars().map(|c|if c.is_ascii_alphanumeric(){c}else{'-'}).collect::<String>();
            let mut batch=files::Batch::default();
            for dir in list(&base.join("projects")){
                let s=norm(&dir.file_name().unwrap_or_default().to_string_lossy());
                if s!=slug && s!=sanitized{continue}
                let mut paths=Vec::new();jsonl(&dir,1,&mut paths);
                for path in paths {batch.scan(a,pilot,&path,root,Session::Unknown,false)?;}
            }
            batch.finish(a,pilot,root)?;
        }
        "codex"=>{
            let base=std::env::var_os("CODEX_HOME").map(PathBuf::from).unwrap_or_else(||home.join(".codex"));
            scope::start(a)?;
            codex(a,&base,root)?;
            scope::finish(a)?
        }
        _=>agy(a,&home.join(".gemini"),root)?
    }
    Ok(())
}

fn codex(a:&mut Archive<'_>,base:&Path,root:&str)->Fallible<()>{
    let mut batch=files::Batch::default();
    let mut paths=Vec::new();
    for d in ["sessions","archived_sessions"] {jsonl(&base.join(d),5,&mut paths)}
    let existing:HashSet<String>=paths.iter().map(|p|norm(&util::posix_str(p))).collect();
    let state=base.join("state_5.sqlite");
    let mut mapped=HashSet::new();
    let mut fallback=Vec::new();
    if state.is_file(){
        let result=(||->Fallible<()>{
            let db=native_db(&state)?;
            let query=format!("SELECT id,rollout_path,cwd,{},{} FROM threads",
                column(&db,"threads","source","''")?,column(&db,"threads","thread_source","''")?);
            let mut q=db.prepare(&query)?;
            let mut rows=q.query([])?;
            while let Some(row)=rows.next()?{
                let cwd:String=row.get(2)?;
                let id:String=row.get(0)?;
                let p=norm(&row.get::<_,Option<String>>(1)?.unwrap_or_default());
                if norm(&cwd)!=root {mapped.insert(p);continue}
                let source=row.get::<_,Option<String>>(3)?.unwrap_or_default();
                let origin=row.get::<_,Option<String>>(4)?.unwrap_or_default();
                let child=origin=="subagent" || source=="subagent" || serde_json::from_str::<Value>(&source).is_ok_and(|s|s.get("subagent").is_some());
                if child {a.coverage.children+=1;mapped.insert(p);continue}
                let job=parse::is_job(&source)||parse::is_job(&origin);
                if existing.contains(&p) {
                    if let Some(path)=paths.iter().find(|f|norm(&util::posix_str(f))==p) {
                        batch.scan(a,"codex",path,root,Session::Mapped(&id),job)?;
                        mapped.insert(p);
                    }
                } else {
                    fallback.push((id,job));
                }
            }
            Ok(())
        })();
        if let Err(e)=result {
            // The live JSONL files remain authoritative if the optional projection
            // is unavailable. Preserve a visible gap for database-only history.
            if !matches!(e.downcast_ref::<rusqlite::Error>(),Some(_)){return Err(e)}
            a.coverage.gaps+=1;
        }
    }
    for p in paths{
        if !mapped.contains(&norm(&util::posix_str(&p))) {batch.scan(a,"codex",&p,root,Session::Unknown,false)?;}
    }
    batch.finish(a,"codex",root)?;
    // A moved rollout can still be discovered above. Its workspace boundary
    // must be known before considering a projection with only thread metadata.
    if !fallback.is_empty() {
        let Ok(history)=native_db(&base.join("thread_history_1.sqlite")) else {
            a.coverage.gaps+=fallback.len();return Ok(())
        };
        for (id,job) in fallback {
            if let Err(e)=history_rows(a,&history,&id,root,job) {
                if !matches!(e.downcast_ref::<rusqlite::Error>(),Some(_)){return Err(e)}
                a.coverage.gaps+=1;
            }
        }
    }
    Ok(())
}

fn history_rows(a:&mut Archive<'_>,db:&Connection,id:&str,root:&str,job:bool)->Fallible<()>{
    let key=util::sha256_hex(format!("codex-db\0{root}\0{id}").as_bytes());
    a.coverage.database+=1;
    if a.db.prepare_cached("SELECT EXISTS(SELECT 1 FROM messages WHERE pilot='codex' AND session=?
        AND kind='scope_break' AND source NOT LIKE 'thread_history_1.sqlite#%'
        AND NOT EXISTS(SELECT 1 FROM trace_controls t WHERE t.id=messages.id))")?
        .query_row([safe_id(id)],|r|r.get::<_,bool>(0))? {
        a.coverage.gaps+=1;return Ok(())
    }
    let cwd=if column(db,"thread_turns","cwd","")?=="cwd" {"t.cwd"}else{"NULL"};
    // Completing or cancelling a turn need not append an item or move the projection cursor.
    let stamp=db.prepare_cached("SELECT next_rollout_ordinal, next_rollout_byte_offset, items_revision,
            items_revision_byte_offset,(SELECT group_concat(turn_id||':'||coalesce(status,'')) FROM
              (SELECT turn_id,status FROM thread_turns WHERE thread_id=?1 ORDER BY turn_id))
            FROM thread_history_projection_state WHERE thread_id=?1")
        .ok().and_then(|mut q|q.query_row([id],|r|Ok(format!("{:?}/{:?}/{:?}/{:?}/{:?}/{}",
            r.get_ref(0)?,r.get_ref(1)?,r.get_ref(2)?,r.get_ref(3)?,r.get_ref(4)?,job))).optional().ok().flatten())
        .map(|s|util::sha256_hex(s.as_bytes())).unwrap_or_default();
    let prev=a.cursor(&key)?;
    if cwd=="NULL" && !prev.turn_cwd && prev.scoped && a.recheck.is_none() && !stamp.is_empty() && prev.stamp==stamp {
        a.coverage.sources+=1;a.coverage.checked+=prev.seen;a.coverage.gaps+=prev.gaps;
        return Ok(())
    }
    let mut c=Cursor{session:safe_id(id),automation:job,stamp,scoped:true,..Cursor::default()};
    let mut q=db.prepare_cached(&format!("SELECT i.item_json,i.turn_id,i.rollout_ordinal,i.created_at_ms,i.item_id,t.status,{cwd}
        FROM thread_items i LEFT JOIN thread_turns t ON t.thread_id=i.thread_id AND t.turn_id=i.turn_id
        WHERE i.thread_id=? AND i.item_type IN ('userMessage','agentMessage','user_message','agent_message')
        ORDER BY i.rollout_ordinal"))?;
    let mut rows=q.query([id])?;
    while let Some(r)=rows.next()?{
        let body:String=r.get(0)?;
        let Ok(mut p)=serde_json::from_str::<Value>(&body) else {c.gaps+=1;continue};
        if !p.is_object(){c.gaps+=1;continue}
        let turn=safe_id(&r.get::<_,String>(1)?);
        let first=turn!=c.turn;
        c.line=r.get(2)?;
        let at=DateTime::<Utc>::from_timestamp_millis(r.get(3)?).map(|t|t.to_rfc3339()).unwrap_or_default();
        let locator=format!("thread_history_1.sqlite#{}:{}",c.session,c.line);
        if first || p.get("cwd").is_some() {
            let directory=r.get::<_,Option<String>>(6)?;
            let explicit=p.get("cwd").map(|v|v.as_str().unwrap_or(""));
            c.turn_cwd|=cwd!="NULL" || explicit.is_some();
            let verified=directory.as_deref().or(explicit);
            let local=verified.map_or(!c.turn_cwd,|s|norm(s)==root) && explicit.is_none_or(|s|norm(s)==root);
            if c.turn_cwd && verified.is_none_or(str::is_empty){c.gaps+=1;}
            if !local && !c.outside {scope::leave(a,&mut c,&locator,&turn,&parse::date(&at))?;}
            if first || c.outside==local {c.begin(turn);}
            c.outside=!local;
        }
        if c.outside {continue}
        p["id"]=Value::String(r.get(4)?);
        // A projection may lack either its assistant item or the turn row.
        // Propagate turn evidence once, or an explicit item stop when it is
        // the only evidence. A completed user item cannot finish the turn.
        let state=r.get::<_,Option<String>>(5)?.filter(|x|!x.trim().is_empty());
        let settle=state.is_some() && first;
        let closing_item=state.is_none() && parse::status(parse::field(&p,"status"))=="interrupted";
        if let Some(s)=state {p["status"]=Value::String(s);}
        let status=parse::status(parse::field(&p,"status"));
        if (settle && status!="unknown") || closing_item {a.finish_turn("codex",&c,&c.turn,status,&parse::date(&at))?;}
        parse::consume(a,"codex",&mut c,&json!({"payload":p,"timestamp":at}),&locator)?;
    }
    a.stats.files_scanned+=1;
    a.save(&key,&c)
}

// A conversation mapping seeds an otherwise unspecified location only once.
// The active directory takes precedence over a list of workspace folders.
pub(super) fn agy_metadata(v:&Value,root:&str)->Option<bool>{
    for k in ["cwd","workspace_uri","workspace"] {
        if let Some(value)=v.get(k) {return Some(value.as_str().is_some_and(|s|norm(s)==root))}
    }
    v.get("workspace_uris").map(|value|value.as_array().is_some_and(|uris|uris.iter().filter_map(Value::as_str).any(|s|norm(s)==root)))
}
fn transcript(dir:&Path)->Option<PathBuf>{
    let logs=dir.join(".system_generated/logs");
    ["transcript_full.jsonl","transcript.jsonl"].iter().map(|n|logs.join(n)).find(|p|p.is_file())
}
fn agy(a:&mut Archive<'_>,base:&Path,root:&str)->Fallible<()>{
    let mut seen=HashSet::new();
    for app in ["antigravity","antigravity-cli"]{
        let path=base.join(app).join("conversation_summaries.db");
        if !path.is_file(){continue}
        let Ok(db)=native_db(&path) else{a.coverage.gaps+=1;continue};
        let col=|name,or|column(&db,"conversation_summaries",name,or);
        let query=format!("SELECT conversation_id, workspace_uris, {}, {}, {}, {} FROM conversation_summaries",
            col("nesting_depth","0")?,col("app_data_dir","''")?,col("step_count","1")?,col("parent_conversation_id","''")?);
        let mut q=db.prepare(&query)?;
        let mut rows=q.query([])?;
        while let Some(r)=rows.next()?{
            let id:String=r.get(0)?;
            if !seen.insert(id.clone()) || id.is_empty() || safe_id(&id)!=id || id=="." || id==".." {continue}
            let Ok(uris)=serde_json::from_str::<Vec<String>>(&r.get::<_,String>(1)?) else{continue};
            if !uris.iter().any(|s|norm(s)==root){continue}
            if r.get::<_,i64>(2)?>0 || !r.get::<_,String>(5)?.is_empty(){a.coverage.children+=1;continue}
            let own:String=r.get(3)?;
            let app=if matches!(own.as_str(),"antigravity"|"antigravity-cli"){&own}else{app};
            if let Some(p)=transcript(&base.join(app).join("brain").join(&id)) {
                files::ingest(a,"antigravity",&p,root,Session::Mapped(&id),false)?;
            } else if r.get::<_,i64>(4)?>0 {a.coverage.gaps+=1;}
        }
    }
    for app in ["antigravity","antigravity-cli"] {
        for dir in list(&base.join(app).join("brain")){
            let id=dir.file_name().unwrap_or_default().to_string_lossy();
            if id.is_empty() || safe_id(&id)!=id || seen.contains(id.as_ref()){continue}
            if let Some(p)=transcript(&dir){files::ingest(a,"antigravity",&p,root,Session::Candidate(&id),false)?;}
        }
    }
    Ok(())
}
