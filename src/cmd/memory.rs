//! Audit local copies against shared memory. Never promote a copy on name or mtime alone.
use crate::{config::Config,domain::shapes,store::runtime,util};
use std::{collections::{BTreeMap,BTreeSet},fs,path::Path};
use serde_json::json;

struct Entry {raw:String,body:String,status:String}
fn inventory(dir:&Path,prefix:&str,cfg:&Config)->Result<BTreeMap<String,Entry>,String>{
    let prefix=prefix.trim_end_matches(['/', '\\']);
    let mut out=BTreeMap::new();
    let mut stack=vec![dir.to_path_buf()];
    while let Some(d)=stack.pop(){
        for item in fs::read_dir(d).map_err(|_|"memory directory unavailable")?{
            let item=item.map_err(|_|"unreadable directory entry")?;
            let ty=item.file_type().map_err(|_|"unreadable file type")?;
            let p=item.path();
            let key=util::posix_str(p.strip_prefix(dir).map_err(|_|"invalid path")?);
            if key.split('/').any(|part|part.starts_with('.')||part=="retired")||cfg.is_excluded(&format!("{prefix}/{key}")) {continue;}
            if ty.is_dir(){stack.push(p);continue;}
            if !ty.is_file() || !key.ends_with(".md") || key.eq_ignore_ascii_case("MEMORY.md"){continue;}
            let raw=fs::read_to_string(&p).map_err(|_|"unreadable memory file")?.replace("\r\n","\n");
            let (fm,body,_)=shapes::split_frontmatter(&raw);
            let status=fm.map(|v|shapes::fm_str(&v,"status")).unwrap_or_default().to_ascii_lowercase();
            out.insert(key,Entry{raw:util::sha256_hex(raw.as_bytes()),body:util::sha256_hex(body.trim().as_bytes()),status});
        }
    }
    Ok(out)
}

fn audit(cfg:&Config,args:&[String])->Result<serde_json::Value,String>{
    if cfg.plug_off(){return Err("memory unavailable with plug out".into());}
    let mut it=args.iter();
    let (mut other,mut details,mut pointers)=(None,false,false);
    while let Some(s)=it.next(){
        match s.as_str(){
            "--compare"=>other=Some(Path::new(it.next().ok_or("missing comparison directory")?)),
            "--details"=>details=true,"--pointers"=>pointers=true,"--json"=>(),
            _=>return Err("unknown memory option".into()),
        }
    }
    let primary=inventory(&cfg.memory_dir(),&cfg.memory_rel,cfg)?;
    let client=other.map(|p|inventory(p,&cfg.memory_rel,cfg)).transpose()?.unwrap_or_default();
    let mut counts=BTreeMap::<&str,usize>::new();
    let mut rows=vec![];
    let mut refs=vec![];
    for key in primary.keys().chain(client.keys()).collect::<BTreeSet<_>>(){
        let status=match (primary.get(key),client.get(key)){
            (Some(a),Some(b)) if a.raw==b.raw=>"identical",
            (Some(a),Some(b)) if a.body==b.body=>"header_or_whitespace",
            (Some(_),Some(_))=>"diverged",
            (Some(_),None) if other.is_none()=>"shared",
            (Some(_),None)=>"shared_only",
            (None,Some(_))=>"client_only",
            _=>unreachable!(),
        };
        *counts.entry(status).or_default()+=1;
        if details{rows.push(json!({"name":key,"state":status}));}
        if let Some(e)=primary.get(key){
            if !matches!(e.status.as_str(),"retired"|"archived"|"candidate"|"pending"){
                refs.push(json!({"file":format!("{}/{key}",cfg.memory_rel.trim_end_matches(['/', '\\'])),"sha256_lf":e.raw}));
            }
        }
    }
    if pointers {
        let dir=cfg.kb_dir();
        let _guard=runtime::state_lock(&dir,"memory-pointers.lock").map_err(|e|e.to_string())?;
        let target=dir.join("memory-pointers.json");
        runtime::publish(&target,&json!({"version":1,"relative_to":"project","entries":refs})).map_err(|e|e.to_string())?;
    }
    Ok(json!({"shared":primary.len(),"compared":other.is_some(),"client":client.len(),"counts":counts,
         "files":rows,"active":refs.len(),"pointers_written":pointers,"native_files_changed":0}))
}

pub fn run(cfg:&Config,args:&[String])->i32{
    match audit(cfg,args){
        Ok(result)=>{println!("{}",serde_json::to_string_pretty(&result).unwrap());0}
        Err(e)=>{eprintln!("memory: {e}");1}
    }
}

/// Opt-in once. Only refresh the generated project-local manifest. Client files stay untouched.
pub(crate) fn refresh(cfg:&Config)->Result<(),String>{
    if cfg.kb_dir().join("memory-pointers.json").is_file() && !cfg.plug_off(){
        audit(cfg,&["--pointers".into()])?;
    }
    Ok(())
}
