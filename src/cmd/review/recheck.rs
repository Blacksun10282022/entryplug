//! Rerun portable checks without promoting, deleting or rewriting experience.
use crate::{config::Config,store::{index::plain_path,search::{self,SearchOpts}},util};
use serde_json::{json,Value};
use std::collections::HashSet;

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
        let pass=match case.get("expect"){
            Some(Value::Null)=>result.rows.is_empty(),
            Some(Value::String(f)) if !f.trim().is_empty()=>result.rows.iter().any(|row|row.file==*f),
            _=>return Err("expect must be an exact file or null for no result".into()),
        };
        let evidence=if result.stale.is_some(){"unknown"}else if pass{"pass"}else{"miss"};
        let action=if evidence!="pass"{"inspect evidence"}else if due || label!=context{"review applicability"}else{"keep"};
        review+=usize::from(action!="keep");
        rows.push(json!({"id":id,"evidence":evidence,"due":due,"action":action}));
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
