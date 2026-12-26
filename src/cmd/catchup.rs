//! Scoped evidence windows. Do not synthesize a reply when there is no final event.
use crate::{config::Config,store};
use rusqlite::{params, OptionalExtension};
use serde_json::{json,Value};

pub fn schema()->Value{
    json!({"name":"catchup","description":"Read the local native transcript, grouped by owner turn. Includes source IDs, time and reply status. Use id for a quoted passage, full for verbatim text. No implicit sync.",
        "inputSchema":{"type":"object","properties":{
        "id":{"type":"string"},"session":{"type":"string"},"pilot":{"type":"string","enum":["claude-code","codex","antigravity"]},
        "k":{"type":"integer","minimum":1,"maximum":40},"before":{"type":"string"},"full":{"type":"boolean"}}}})
}

fn read_row(row:&rusqlite::Row,full:bool)->rusqlite::Result<Value>{
    let body:String=row.get(7)?;
    let (body,cut)=if full {(body,false)}else if let Some((end,_))=body.char_indices().nth(420){(format!("{}…",&body[..end]),true)}else{(body,false)};
    Ok(json!({"id":row.get::<_,String>(0)?,"pilot":row.get::<_,String>(1)?,"session":row.get::<_,String>(2)?,
        "at":row.get::<_,String>(3)?,"role":row.get::<_,String>(4)?,"kind":row.get::<_,String>(5)?,"status":row.get::<_,String>(6)?,
        "text":body,"truncated":cut,"ordinal":row.get::<_,i64>(8)?,"parent_id":row.get::<_,String>(9)?}))
}

pub fn get(cfg:&Config,a:&Value)->Result<Value,String>{
    if cfg.plug_off() || cfg.is_excluded("archive-v3/messages.md"){return Err("archive not available under current policy".into());}
    let path=cfg.kb_dir().join("archive-v3.sqlite");
    if path.is_symlink(){return Err("unsafe archive link".into());}
    let db=store::open_ro(&path).map_err(|_|"archive unavailable; run plug trace sync")?;
    db.execute_batch("PRAGMA trusted_schema=OFF; BEGIN").map_err(|e|e.to_string())?;
    let s=|k:&str|a[k].as_str().unwrap_or("");
    let (pilot,session,id,before)=(s("pilot"),s("session"),s("id"),s("before"));
    if !matches!(pilot,""|"codex"|"claude-code"|"antigravity"){return Err("unknown pilot".into());}
    let full=a["full"].as_bool().unwrap_or(false);
    let k=a["k"].as_u64().unwrap_or(6).clamp(1,40) as i64;
    let columns="SELECT id,pilot,session,at,role,kind,status,body,ordinal,parent_id FROM messages ";
    let allowed=|v:&Value| !cfg.is_excluded(&format!("archive-v3/{}.md",v["id"].as_str().unwrap_or("")));
    let mut out=vec![];
    let err=|e:rusqlite::Error|e.to_string();
    let has_stops=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='trace_interruptions')",
        [],|r|r.get::<_,bool>(0)).map_err(err)?;
    let stmt=format!("{columns} WHERE (?1='' OR pilot=?1) AND (?2='' OR session=?2) AND (?3='' OR at<?3)
        AND ((?4='' AND role='user') OR (?4<>'' AND id=?4)) ORDER BY at DESC,ordinal DESC,id DESC");
    let mut q=db.prepare(&stmt).map_err(err)?;
    let rows=q.query_map(params![pilot,session,before,id],|r|read_row(r,full)).map_err(err)?;
    for row in rows{
        let turn=row.map_err(err)?;
        if !allowed(&turn){continue;}
        let (p,t,n,key)=(&turn["pilot"],&turn["session"],&turn["ordinal"],&turn["id"]);
        let adjacent=|where_sql:&str|->Result<Option<Value>,String>{
            let sql=format!("{columns} WHERE pilot=?1 AND session=?2 AND (?5='' OR at<?5) AND {where_sql} LIMIT 1");
            db.query_row(&sql,params![p.as_str(),t.as_str(),n.as_i64(),key.as_str(),before],|r|read_row(r,full)).optional().map(|row|row.filter(&allowed)).map_err(err)
        };
        let mut item=json!({});
        if turn["role"]=="user" {
            let reply=adjacent("parent_id=?4 AND ordinal>?3 AND role='assistant' AND
                (kind='final' OR (kind IN ('progress','unknown') AND status IN ('partial','interrupted')))
                ORDER BY (kind='final') DESC,ordinal DESC")?;
            item["reply_status"]=reply.as_ref().map_or(json!("unknown"),|r|r["status"].clone());
            if reply.is_none() && has_stops && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM trace_interruptions WHERE parent_id=?1 AND (?2='' OR at<?2))",
                params![key.as_str(),before],|r|r.get::<_,bool>(0)).map_err(err)? {
                item["reply_status"]=json!("interrupted");
            }
            item["reply"]=json!(reply.filter(|r|r["kind"]=="final"));
            // A short choice is uninterpretable on its own. Preserve the immediate prior
            // question as context, never infer that it was accepted or that it was owner text.
            if turn["kind"]=="annotation" || turn["text"].as_str().unwrap_or("").chars().count()<=24 {
                item["preceding_context"]=json!(adjacent("ordinal<?3 AND id<>?4 AND (role='quote' OR (role='assistant' AND kind='final') OR role='user') ORDER BY ordinal DESC")?);
            }
        }
        item["message"]=turn;
        out.push(item);
        if out.len()>=k as usize {break;}
    }
    Ok(json!({"source":"archive-v3","order":"newest first","turns":out}))
}

pub fn run(cfg:&Config,args:&[String])->i32{
    let (mut a,mut json_out,mut iter)=(json!({}),false,args.iter());
    while let Some(k)=iter.next(){
        match k.as_str(){
            "--pilot"|"--id"|"--before"|"--session"=>if let Some(v)=iter.next(){a[&k[2..]]=json!(v)}else{return 2},
            "-k"|"--k"=>if let Some(v)=iter.next().and_then(|v|v.parse::<u64>().ok()){a["k"]=json!(v)}else{return 2},
            "--full"=>a["full"]=json!(true),"--json"=>json_out=true,_=>{eprintln!("unknown catchup flag");return 2;}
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
                if item["message"]["role"]=="user" && item["reply"].is_null(){
                    println!("[no verified final reply · {}]",item["reply_status"].as_str().unwrap_or("unknown"));
                }
                println!();
            }
            0
        }
    }
}
