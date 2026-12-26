//! Scoped evidence windows. Do not synthesize a reply when there is no final event.
use crate::{config::Config,store};
use rusqlite::{params, OptionalExtension};
use serde_json::{json,Value};

pub fn schema()->Value{
    json!({"name":"catchup","description":"Read the local native transcript, grouped by owner turn. Includes source IDs, time and reply status. Use id for a quoted passage, full for verbatim text. No implicit sync. Filter by comma-separated pilots, literal topic in request or final reply, and local time [since,before). Blind returns owner messages only.",
        "inputSchema":{"type":"object","properties":{
        "id":{"type":"string"},"session":{"type":"string"},"pilot":{"type":"string","description":"codex, claude-code, antigravity or comma-separated subset"},
        "topic":{"type":"string"},"blind":{"type":"boolean"},"since":{"type":"string","description":"15m, 2h, 3d or ISO time"},
        "k":{"type":"integer","minimum":1,"maximum":40},"before":{"type":"string"},"full":{"type":"boolean"}}}})
}

fn read_row(row:&rusqlite::Row,full:bool)->rusqlite::Result<Value>{
    let body:String=row.get(7)?;
    let (body,cut)=if full {(body,false)}else if let Some((end,_))=body.char_indices().nth(420){(format!("{}…",&body[..end]),true)}else{(body,false)};
    Ok(json!({"id":row.get::<_,String>(0)?,"pilot":row.get::<_,String>(1)?,"session":row.get::<_,String>(2)?,
        "at":row.get::<_,String>(3)?,"role":row.get::<_,String>(4)?,"kind":row.get::<_,String>(5)?,"status":row.get::<_,String>(6)?,
        "text":body,"truncated":cut,"ordinal":row.get::<_,i64>(8)?,"parent_id":row.get::<_,String>(9)?}))
}

// The archive stores millisecond local wall time. Normalize offsets before comparison.
pub(super) fn bound(s:&str,relative:bool)->Result<String,String>{
    use chrono::{DateTime,Local,NaiveDateTime,TimeDelta};
    if s.is_empty(){return Ok(String::new());}
    let stamp=|v:NaiveDateTime|v.format("%Y-%m-%dT%H:%M:%S%.3f").to_string();
    if relative && s.ends_with(['m','h','d']) {
        let n=&s[..s.len()-1];
        let unit=match s.as_bytes().last(){Some(b'm')=>60,Some(b'h')=>3600,_=>86400};
        return n.parse::<i64>().ok().filter(|&v|v>0 && n.bytes().all(|b|b.is_ascii_digit()))
            .and_then(|v|v.checked_mul(unit)).and_then(TimeDelta::try_seconds)
            .and_then(|d|Local::now().checked_sub_signed(d)).filter(|d|d.timestamp()>=0)
            .map(|d|stamp(d.naive_local())).ok_or_else(||"invalid relative time".into());
    }
    DateTime::parse_from_rfc3339(s).map(|d|d.with_timezone(&Local).naive_local())
        .or_else(|_|NaiveDateTime::parse_from_str(s,"%Y-%m-%dT%H:%M:%S%.f"))
        .or_else(|_|chrono::NaiveDate::parse_from_str(s,"%Y-%m-%d").map(|d|d.and_time(chrono::NaiveTime::MIN)))
        .map(stamp).map_err(|_|"invalid ISO timestamp".into())
}

pub fn get(cfg:&Config,a:&Value)->Result<Value,String>{
    filtered(cfg,a,false)
}

pub(super) fn filtered(cfg:&Config,a:&Value,owner_only:bool)->Result<Value,String>{
    if let Some(map)=a.as_object(){
        for (name,value) in map {
            let ok=match name.as_str(){
                "k"=>value.as_u64().is_some_and(|k|(1..=40).contains(&k)),
                "full"|"blind"=>value.is_boolean(),
                "pilot"|"topic"|"session"|"id"|"since"|"before"=>value.as_str().is_some_and(|s|!s.trim().is_empty() && s.len()<=1024 && !s.contains('\0')),
                _=>false,
            };
            if !ok{return Err("invalid catchup filter".into());}
        }
    } else if !a.is_null(){return Err("expected an object".into());}
    let path=cfg.readable_archive()?;
    let db=store::open_ro(&path).map_err(|_|"archive unavailable; run plug trace sync")?;
    db.execute_batch("PRAGMA trusted_schema=OFF; BEGIN").map_err(|e|e.to_string())?;
    let s=|k:&str|a[k].as_str().unwrap_or("");
    let (pilot,session,id,before)=(s("pilot"),s("session"),s("id"),s("before"));
    let pilots:Vec<_>=pilot.split(',').map(str::trim).collect();
    if !pilot.is_empty() && pilots.iter().any(|p|!matches!(*p,"codex"|"claude-code"|"antigravity")){return Err("unknown pilot".into());}
    let pilot=format!(",{},",pilots.join(","));
    let (since,before,topic)=(bound(s("since"),true)?,bound(before,false)?,s("topic").trim().to_ascii_lowercase());
    if !before.is_empty() && since>=before {return Err("empty time range".into());}
    let blind=a["blind"].as_bool().unwrap_or(false);
    if blind && !id.is_empty(){return Err("blind mode does not accept an event id".into());}
    let full=a["full"].as_bool().unwrap_or(false);
    let k=a["k"].as_u64().unwrap_or(6).clamp(1,40) as i64;
    let columns="SELECT id,pilot,session,at,role,kind,status,body,ordinal,parent_id FROM messages ";
    let allowed=|v:&Value| !cfg.is_excluded(&format!("archive-v3/{}.md",v["id"].as_str().unwrap_or("")));
    let mut out=vec![];
    let err=|e:rusqlite::Error|e.to_string();
    let has_stops=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='trace_interruptions')",
        [],|r|r.get::<_,bool>(0)).map_err(err)?;
    let stmt=format!("{columns} WHERE at>=?5 AND (?1=',,' OR instr(?1,','||pilot||',')) AND (?2='' OR session=?2) AND (?3='' OR at<?3)
        AND (?6='' OR instr(lower(body),?6)>0 OR (?8 AND (length(body)<=48 OR kind='annotation')) OR (?7 AND (id IN
            (SELECT parent_id FROM messages WHERE at>=?5 AND (?3='' OR at<?3) AND role='assistant' AND kind='final' AND instr(lower(body),?6)>0))))
        AND ((?4='' AND role='user') OR (?4<>'' AND id=?4)) ORDER BY at DESC,ordinal DESC,id DESC");
    let mut q=db.prepare(&stmt).map_err(err)?;
    let rows=q.query_map(params![pilot,session,before,id,since,topic,!blind && !owner_only && id.is_empty(),id.is_empty()],|r|Ok((read_row(r,full)?, topic.is_empty() || r.get::<_,String>(7)?.to_ascii_lowercase().contains(&topic)))).map_err(err)?;
    for row in rows{
        let (turn,direct)=row.map_err(err)?;
        if !allowed(&turn){continue;}
        let (p,t,n,key)=(&turn["pilot"],&turn["session"],&turn["ordinal"],&turn["id"]);
        let adjacent=|where_sql:&str|->Result<Option<Value>,String>{
            let sql=format!("{columns} WHERE pilot=?1 AND session=?2 AND at>=?6 AND (?5='' OR at<?5) AND {where_sql} LIMIT 1");
            let row=db.query_row(&sql,params![p.as_str(),t.as_str(),n.as_i64(),key.as_str(),before,since],|r|read_row(r,full)).optional().map_err(err)?;
            Ok(match row {Some(v) if allowed(&v)=>Some(v),_=>None})
        };
        // A short reversal may omit the topic entirely. Bind only to
        // visible owner text, never to an assistant-only keyword in a blind run.
        let mut direct=direct;
        let mut item=json!({});
        if !direct && (turn["kind"]=="annotation" || turn["text"].as_str().is_some_and(|s|s.chars().count()<=48)){
            if let Some(owner)=adjacent("ordinal<?3 AND id<>?4 AND role='user' ORDER BY ordinal DESC")?{
                direct=db.query_row("SELECT instr(lower(body),?1)>0 FROM messages WHERE id=?2",params![topic,owner["id"].as_str()],|r|r.get::<_,bool>(0)).map_err(err)?;
                if direct {item["topic_match"]=json!("preceding owner message");}
            }
        }
        if (blind || owner_only) && !direct {continue;}
        if !blind && turn["role"]=="user" {
            let reply=adjacent("parent_id=?4 AND ordinal>?3 AND role='assistant' AND
                (kind='final' OR (kind IN ('progress','unknown') AND status IN ('partial','interrupted')))
                ORDER BY (kind='final') DESC,ordinal DESC")?;
            item["reply_status"]=reply.as_ref().map_or(json!("unknown"),|r|r["status"].clone());
            if reply.is_none() && has_stops && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM trace_interruptions WHERE parent_id=?1 AND at>=?3 AND (?2='' OR at<?2))",
                params![key.as_str(),before,since],|r|r.get::<_,bool>(0)).map_err(err)? {
                item["reply_status"]=json!("interrupted");
            }
            item["reply"]=json!(reply.filter(|r|r["kind"]=="final"));
            // A short choice is uninterpretable on its own. Preserve the immediate prior
            // question as context, never infer that it was accepted or that it was owner text.
            if turn["kind"]=="annotation" || turn["text"].as_str().unwrap_or("").chars().count()<=24 {
                item["preceding_context"]=json!(adjacent("ordinal<?3 AND id<>?4 AND (role='quote' OR (role='assistant' AND kind='final') OR role='user') ORDER BY ordinal DESC")?);
            }
            if !direct {
                let mut found=None;
                for key in ["reply","preceding_context"] {
                    if let Some(id)=item[key]["id"].as_str(){
                        if db.query_row("SELECT instr(lower(body),?1)>0 FROM messages WHERE id=?2",params![topic,id],|row|row.get::<_,bool>(0)).map_err(err)?{
                            found=Some(key);break;
                        }
                    }
                }
                let Some(source)=found else {continue;};
                item["topic_match"]=json!(source);
            }
        }
        item["message"]=turn;
        out.push(item);
        if out.len()>=k as usize {break;}
    }
    Ok(json!({"source":"archive-v3","order":"newest first","turns":out,"blind":blind,"since":since,"before":before}))
}

pub fn run(cfg:&Config,args:&[String])->i32{
    let (mut a,mut json_out,mut iter)=(json!({}),false,args.iter());
    while let Some(k)=iter.next(){
        match k.as_str(){
            "--pilot"|"--since"|"--topic"|"--id"|"--before"|"--session"=>if let Some(v)=iter.next(){a[&k[2..]]=json!(v)}else{return 2},
            "-k"|"--k"=>if let Some(v)=iter.next().and_then(|v|v.parse::<u64>().ok()){a["k"]=json!(v)}else{return 2},
            "--blind"=>a["blind"]=json!(true),"--full"=>a["full"]=json!(true),"--json"=>json_out=true,_=>{eprintln!("unknown catchup flag");return 2;}
        }
    }
    match get(cfg,&a){
        Err(e)=>{eprintln!("catchup: {e}");1},
        Ok(v)=>{
            if json_out{println!("{v}");return 0;}
            for item in v["turns"].as_array().unwrap(){
                for key in ["preceding_context","message","reply"] {
                    let row=&item[key];if row.is_null(){continue;}
                    let s=|k:&str|row[k].as_str().unwrap_or("");
                    println!("{} · {} · {} · {} [{}]  {}\n{}",s("at"),s("pilot"),s("role"),s("kind"),s("status"),s("id"),s("text"));
                }
                if v["blind"]!=true && item["message"]["role"]=="user" && item["reply"].is_null(){
                    println!("[no verified final reply · {}]",item["reply_status"].as_str().unwrap_or("unknown"));
                }
                println!();
            }
            0
        }
    }
}
