//! Rerun portable checks without promoting, deleting or rewriting experience.
use crate::{config::Config,store::{index::plain_path,search::{self,SearchOpts}},util};
use serde_json::{json,Value};
use std::{cell::OnceCell, collections::HashSet};

// A filename establishes retrieval only. A review also needs unchanged evidence
// and no incoming corrections. Never return the contents of a check target.
fn verify(cfg:&Config,file:&str,corrections:&OnceCell<Option<HashSet<String>>>)->Option<(String,bool)>{
    if cfg.is_excluded(file) || !plain_path(&cfg.root,file) || !file.ends_with(".md"){return None;}
    let path=cfg.root.join(file);
    if path.metadata().ok()?.len()>4*1024*1024{return None;}
    let text=std::fs::read_to_string(&path).ok()?.replace("\r\n","\n");
    let corrected=path.parent()==Some(cfg.records_dir().as_path())
        && corrections.get_or_init(||super::records::corrected_files(cfg)).as_ref()?.contains(file);
    let expired=cfg.tools.iter().find(|tool|path.starts_with(tool.dir.join("materials"))).is_some_and(|tool|{
        let fm=super::shapes::split_frontmatter(&text).0.unwrap_or_default();
        super::evidence::material_expired(tool,&path,&fm,util::today())
    });
    Some((util::sha256_hex(text.as_bytes()),!corrected && !expired && crate::cmd::memory::active(&text)))
}

fn check(cfg:&Config, args:&[String])->Result<Value,String>{
    let [name,flag,context]=args else{return Err("expected FILE --context LABEL".into());};
    if flag!="--context" || context.trim().is_empty() || !name.ends_with(".json")
        || !plain_path(&cfg.root,name) || cfg.is_excluded(name){return Err("invalid local check file or context".into());}
    let path=cfg.root.join(name);
    if !path.metadata().is_ok_and(|m|m.is_file() && m.len()<=262144){return Err("expected a file up to 256 KiB".into());}
    let raw=std::fs::read(path).map_err(|_|"unreadable check file")?;
    let pack:Value=serde_json::from_slice(&raw).map_err(|_|"expected a JSON check file")?;
    let label=pack["context"].as_str().filter(|s|!s.is_empty()).ok_or("missing reference context")?;
    let cases=pack["cases"].as_array().filter(|a|(1..=64).contains(&a.len())).ok_or("expected 1..64 checks")?;
    let corrections=OnceCell::new();
    let mut ids=HashSet::new();
    let mut rows=vec![];
    let mut review=0;
    for case in cases{
        let text=|k:&str|case[k].as_str().map(str::trim).filter(|s|!s.is_empty()).ok_or("missing check field");
        let id=text("id")?;
        if !ids.insert(id){return Err("duplicate case id".into());}
        let due=super::shapes::parse_day(text("review_on")?).ok_or("invalid review date")?<=util::today();
        let opts=SearchOpts{queries:vec![text("query")?.into()],scope:case.get("scope").map(|_|text("scope")).transpose()?.unwrap_or("tools").into(),..Default::default()};
        let result=search::search(cfg,&opts)?;
        let mut observed=None;
        let mut evidence=match case.get("expect"){
            Some(Value::Null) if case.get("expect_sha256").is_none()=>if result.rows.is_empty(){"pass"}else{"miss"},
            Some(Value::String(f)) if !f.trim().is_empty()=>{
                let pin=case.get("expect_sha256").map(|v|v.as_str()
                    .filter(|s|s.len()==64 && s.bytes().all(|b|b.is_ascii_hexdigit()))
                    .ok_or("expected a 64-digit expect_sha256")).transpose()?;
                if !result.rows.iter().any(|r|r.file==*f){"miss"}
                else if let Some((digest,active))=verify(cfg,f,&corrections){
                    observed=Some(digest.clone());
                    if !active{"review status"}else if let Some(pin)=pin{
                        if pin.eq_ignore_ascii_case(&digest){"pass"}else{"changed"}
                    }else{"unverified"}
                }else{"unknown"}
            }
            _=>return Err("expect must be an exact file or null for no result".into()),
        };
        if result.stale.is_some(){evidence="unknown";}
        let action=if evidence!="pass"{"inspect evidence"}else if due || label!=context{"review applicability"}else{"keep"};
        review+=usize::from(action!="keep");
        rows.push(json!({"id":id,"evidence":evidence,"evidence_sha256":observed,"due":due,"action":action}));
    }
    Ok(json!({"version":util::VERSION,"context_changed":label!=context,"check_sha256":util::sha256_hex(&raw),
        "review":review,"changed_files":0,"cases":rows}))
}

pub fn run(cfg:&Config,args:&[String])->i32{
    match check(cfg,args){
        Ok(v)=>{println!("{v}");if v["review"]==0{0}else{1}},
        Err(e)=>{eprintln!("recheck: {e}");2}
    }
}
