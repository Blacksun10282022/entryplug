//! Audit local copies against shared memory. Never promote a copy on name or mtime alone.
use crate::{config::{memory_leaf,Config},domain::shapes,store::runtime,util};
use std::{collections::{BTreeMap,BTreeSet},fs,path::Path};
use serde_json::json;

struct Entry {raw:String,body:String,active:bool}

pub(crate) fn active(raw:&str)->bool{
    let (fm,_,error)=shapes::split_frontmatter(raw);
    if error.is_some(){return false;}
    let Some(fm)=fm else{return true;};
    let field=|k|shapes::fm_str(&fm,k).to_ascii_lowercase();
    let until=field("expires");
    !matches!(field("status").as_str(),"retired"|"archived"|"candidate"|"pending"|"superseded"|"withdrawn"|"expired")
        && !matches!(field("scope").as_str(),"once"|"turn"|"session"|"temporary")
        && (!fm.contains_key("expires") || shapes::parse_day(&until).is_some_and(|d|d>=chrono::Local::now().date_naive()))
}

// A client keeps a key and optionally the last digest. Never follow a path
// supplied by a client outside the shared project memory.
pub fn resolve(cfg:&Config,key:&str,expected:Option<&str>)->Result<serde_json::Value,String>{
    let rel=format!("{}/{}",cfg.memory_rel.trim_end_matches(['/', '\\']),key);
    let unavailable=json!({"state":"unavailable","action":"discard client copy"});
    if cfg.plug_off() || !cfg.shape_ok(){return Err("shared memory unavailable".into());}
    if !memory_leaf(key)
        || cfg.is_excluded(&rel) || !crate::store::index::plain_path(&cfg.root,&rel){return Ok(unavailable);}
    let mut path=cfg.memory_dir();
    for part in key.split('/') {
        // Check the actual spelling, including on case-insensitive volumes.
        if !fs::read_dir(&path).is_ok_and(|mut entries|entries.any(|e|e.is_ok_and(|e|e.file_name()==part))){return Ok(unavailable);}
        path.push(part);
    }
    let Ok(mut input)=fs::File::open(&path) else{return Ok(unavailable);};
    use std::io::Read;
    let mut text=String::new();
    (&mut input).take(2_097_153).read_to_string(&mut text).map_err(|_|"unreadable memory")?;
    if text.len()>2_097_152 || !active(&text){return Ok(unavailable);}
    let raw=text.replace("\r\n","\n");
    let sha=util::sha256_hex(raw.as_bytes());
    let (fm,body,_)=shapes::split_frontmatter(&raw);
    let field=|k:&str|fm.as_ref().map(|m|shapes::fm_str(m,k)).filter(|s|!s.is_empty());
    Ok(json!({"state":if expected.is_some_and(|v|v!=sha){"changed"}else{"active"},
        "key":key,"file":rel,"sha256_lf":sha,"text":body,"scope":field("scope"),"expires":field("expires"),"status":field("status")}))
}

fn classify(text:&str)->&'static str{
    let t=text.trim().to_ascii_lowercase();
    let has=|terms:&[&str]|terms.iter().any(|s|t.contains(s));
    if has(&["不用记","不必记","无需记","按之前","和之前","跟之前","本次之后","本轮之后","这轮之后",
        "不是以后","不要以后","不要一直","不是这个项目","不是本项目","不是每次","不用一直","并非","他说","她说","有人说","转述","引用","提到","原话","曾说",
        "\"","‘","’","「","」","『","』","\u{60}","not always","never said","not from now","do not remember",
        "don't remember","no need to remember","said ","says ","told me","as before"]) || t.matches('\'').count()>1 {return "clarify";}
    if has(&["下次","仅一次","以后照旧","这一次","?","？","如果","这次以后","这次之后","除非","但是","不要记","别记","假如","“","”","if ","unless ","after this"]){return "clarify";}
    let options=[
        ("turn",has(&["这次","本次","仅此","这一轮","这轮","这回","this time","this turn"])),
        ("project",has(&["这个项目","本项目","这个仓库","本仓库","this project","this repo"])),
        ("until",has(&["之前","截止","截至","到月底","until "])),
        ("future",has(&["以后","今后","一直","每次","from now on","always "]))];
    let mut matches=options.iter().filter(|p|p.1);
    match (matches.next(),matches.next()){(Some(p),None)=>p.0,_=>"clarify"}
}
pub(super) fn linked(path:&Path)->bool{
    #[cfg(windows)]
    {use std::os::windows::fs::MetadataExt;path.symlink_metadata().is_ok_and(|m|m.file_attributes()&0x400!=0)}
    #[cfg(not(windows))]
    {path.is_symlink()}
}
fn inventory(dir:&Path,prefix:&str,cfg:&Config)->Result<BTreeMap<String,Entry>,String>{
    let prefix=prefix.trim_end_matches(['/', '\\']);
    let mut out=BTreeMap::new();
    if !dir.exists(){return Err("memory directory unavailable".into());}
    if dir.ancestors().any(linked){return Err("unsafe memory link".into());}
    let mut stack=vec![dir.to_path_buf()];
    while let Some(d)=stack.pop(){
        for item in fs::read_dir(d).map_err(|_|"memory directory unavailable")?{
            let item=item.map_err(|_|"unreadable directory entry")?;
            let ty=item.file_type().map_err(|_|"unreadable file type")?;
            let p=item.path();
            if linked(&p){continue;}
            let key=util::posix_str(p.strip_prefix(dir).map_err(|_|"invalid path")?);
            if key.split('/').any(|part|part.starts_with('.')||part.eq_ignore_ascii_case("retired"))||cfg.is_excluded(&format!("{prefix}/{key}")) {continue;}
            if ty.is_dir(){stack.push(p);continue;}
            if !ty.is_file() || !memory_leaf(&key){continue;}
            let raw=fs::read_to_string(&p).map_err(|_|"unreadable memory file")?.replace("\r\n","\n");
            let (_,body,_)=shapes::split_frontmatter(&raw);
            out.insert(key,Entry{raw:util::sha256_hex(raw.as_bytes()),body:util::sha256_hex(body.trim().as_bytes()),active:active(&raw)});
        }
    }
    Ok(out)
}

// Only the exact project manifest opts into automatic updates. Leave foreign
// formats or local annotations intact, including annotations on a single key.
fn managed(bytes:&[u8])->bool {
    let Ok(v)=serde_json::from_slice::<serde_json::Value>(bytes) else{return false};
    v.as_object().is_some_and(|o|o.len()==3) && v["version"]==1 && v["relative_to"]=="project"
        && v["entries"].as_array().is_some_and(|entries|entries.iter().all(|entry|{
            entry.as_object().is_some_and(|o|o.len()==3)
                && entry["key"].is_string() && entry["file"].is_string()
                && entry["sha256_lf"].as_str().is_some_and(|h|h.len()==64 && h.bytes().all(|c|c.is_ascii_hexdigit()))
        }))
}

fn audit(cfg:&Config,args:&[String])->Result<serde_json::Value,String>{
    if cfg.plug_off(){return Err("memory unavailable with plug out".into());}
    let a:Vec<_>=args.iter().map(String::as_str).filter(|s|*s!="--json").collect();
    match &a[..]{
        ["--resolve",key]=>return resolve(cfg,key,None),
        ["--resolve",key,"--expect",digest]=>return resolve(cfg,key,Some(digest)),
        ["--classify",text]=>return Ok(json!({"suggestion":classify(text),"saved":false})),
        _=>(),
    }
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
        if details{rows.push(json!({"name":key,"state":status,"shared_sha256":primary.get(key).map(|e|&e.raw),
            "client_sha256":client.get(key).map(|e|&e.raw),"active":primary.get(key).is_some_and(|e|e.active),
            "action":match (primary.get(key),client.get(key)){
                (Some(e),_) if !e.active=>"discard client hint",
                (None,_)=>"local only, do not promote",
                (_,Some(_)) if status=="diverged"=>"compare evidence, keep both",
                _=>"use shared reference"}}));}
        if let Some(e)=primary.get(key){
            if e.active{
                refs.push(json!({"key":key,"file":format!("{}/{key}",cfg.memory_rel),"sha256_lf":e.raw}));
            }
        }
    }
    if pointers {
        let dir=cfg.kb_dir();
        let _guard=runtime::state_lock(&dir,"memory-pointers.lock").map_err(|e|e.to_string())?;
        let target=dir.join("memory-pointers.json");
        if linked(&target){return Err("memory pointer link preserved".into());}
        let old=match fs::read(&target){
            Ok(bytes) if managed(&bytes)=>Some(bytes),
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>None,
            _=>return Err("unrecognized memory-pointers.json preserved, inspect before replacing".into()),
        };
        let data=json!({"version":1,"relative_to":"project","entries":refs}).to_string();
        if old.as_deref()!=Some(data.as_bytes()){
            runtime::publish_if(&target,data.as_bytes(),old.is_some(),||{
                if let Some(bytes)=old{
                    if linked(&target)||fs::read(&target)?!=bytes{return Err(std::io::Error::other("manifest changed"));}
                }
                Ok(())
            }).map_err(|e|e.to_string())?;
        }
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
    let path=cfg.kb_dir().join("memory-pointers.json");
    if !cfg.plug_off() && !linked(&path) && fs::read(path).is_ok_and(|v|managed(&v)){
        audit(cfg,&["--pointers".into()])?;
    }
    Ok(())
}
