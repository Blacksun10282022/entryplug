//! Two-phase local review. A receipt records a digest of the independent
//! judgment before disclosure. This is workflow discipline, not access control.
use crate::{config::Config,store::{index::plain_path,runtime},util::sha256_hex};
use serde_json::{json,Value};
use std::{fs,io::{self,Read},path::PathBuf};

fn path(cfg:&Config,ticket:&str,phase:&str)->Result<PathBuf,String>{
    let p=cfg.kb_dir().join(format!("review-{ticket}.{phase}.json"));
    if ticket.len()!=64 || !ticket.bytes().all(|c|c.is_ascii_hexdigit())
        || !plain_path(&cfg.root,&cfg.rel(&p)) || cfg.is_excluded(&cfg.rel(&p)){return Err("unsafe review path".into());}
    Ok(p)
}

fn context(cfg:&Config,artifact:&str)->Result<Value,String>{
    let mut out=json!({"project":sha256_hex(cfg.root.to_string_lossy().as_bytes())});
    // Ask Git for packed refs and worktree revisions without relaxing file-access rules.
    if cfg.root.join(".git").exists() && !cfg.is_excluded(".git/HEAD"){
        if super::memory::linked(&cfg.root.join(".git")){return Err("linked Git directory".into());}
        let git=|args:&[&str]|crate::util::git_run(&cfg.root,args,
            &[("GIT_OPTIONAL_LOCKS","0"),("GIT_NO_LAZY_FETCH","1"),("GIT_TERMINAL_PROMPT","0")],
            &["GIT_DIR","GIT_WORK_TREE","GIT_COMMON_DIR","GIT_NAMESPACE","GIT_OBJECT_DIRECTORY"]).ok()
            .filter(|v|v.status.success()).map(|v|String::from_utf8_lossy(&v.stdout).trim().to_string());
        let branch=git(&["--git-dir=.git","symbolic-ref","-q","HEAD"]);
        let revision=git(&["--git-dir=.git","rev-parse","--verify","HEAD"]);
        if branch.is_none() && revision.is_none(){return Err("cannot verify local Git context".into());}
        out["head"]=json!(branch);out["revision"]=json!(revision);
    }
    if !artifact.is_empty(){
        if !plain_path(&cfg.root,artifact) || cfg.is_excluded(artifact) || artifact.split('/').any(|s|s.starts_with('.')){
            return Err("unsafe artifact".into());
        }
        let file=cfg.root.join(artifact);
        if !file.metadata().is_ok_and(|m|m.is_file() && m.len()<=16_777_216){return Err("expected a local artifact up to 16 MiB".into());}
        out["artifact"]=artifact.into();
        out["sha256"]=sha256_hex(&fs::read(file).map_err(|_|"artifact unavailable")?).into();
    }
    Ok(out)
}

fn digest(v:&Value)->String {sha256_hex(v.to_string().as_bytes())}

const SHORT_CONTEXT_NOTE:&str="Preceding context may be omitted; verify context before treating a short answer or missing context as authorization.";

// Strip peer fields for blind review. Mark short answers strictly from owner text.
fn blind_turns(turns:&Value)->(Value,Option<&'static str>){
    let mut out=Vec::new();
    let mut note=None;
    for item in turns.as_array().into_iter().flatten(){
        let mut msg=item["message"].clone();
        let short=msg["kind"]=="annotation"
            || msg["text"].as_str().unwrap_or("").trim().chars().count()<=24
            || item["topic_match"]=="preceding owner message";
        if !item["unverified_followup"].is_null(){
            msg["unverified_followup"]=item["unverified_followup"].clone();
            msg["context_note"]=json!(super::catchup::UNVERIFIED);
            note=Some(super::catchup::UNVERIFIED);
        } else if short{
            msg["context_note"]=json!(SHORT_CONTEXT_NOTE);
            note.get_or_insert(SHORT_CONTEXT_NOTE);
        }
        out.push(msg);
    }
    (Value::Array(out),note)
}

fn open(cfg:&Config,args:&[String])->Result<Value,String>{
    let mut query=json!({"full":true});
    let mut focus="";
    let mut artifact="";
    for pair in args.chunks(2){
        let [name,text]=pair else{return Err("expected an option value".into());};
        match name.as_str(){
            "--focus"=>focus=text.trim(),"--artifact"=>artifact=text,
            "--topic"|"--since"|"--pilot"|"--session"|"--before"=>query[&name[2..]]=text.clone().into(),
            _=>return Err("unknown review option".into()),
        }
    }
    if focus.is_empty() || !query["topic"].is_string(){return Err("specify --focus and --topic".into());}
    if focus.chars().count()>240{return Err("--focus must be at most 240 characters".into());}
    if let Some(s)=query["since"].as_str(){query["since"]=super::catchup::bound(s,true)?.into();}
    // Bind both reads to the same IDs and content. Do not write any transcript copy.
    let full=super::catchup::filtered(cfg,&query,true)?;
    let (blind,note)=blind_turns(&full["turns"]);
    if blind.as_array().unwrap().is_empty(){return Err("no matching evidence".into());}
    let ctx=context(cfg,artifact)?;
    let brief=json!({"context":ctx,"query":query,"focus":focus,"evidence":digest(&full),"opened":chrono::Utc::now().to_rfc3339()});
    let ticket=digest(&brief);
    let target=path(cfg,&ticket,"brief")?;
    runtime::publish_if(&target,brief.to_string().as_bytes(),false,||Ok(())).map_err(|_|"cannot publish brief")?;
    let mut out=json!({"ticket":ticket,"focus":focus,"context":ctx,"owner_turns":blind,
        "next":"Give the receiver only this brief in a fresh context. Set ENTRYPLUG_BLIND_TICKET to this ticket in that process. Pipe its independent judgment to plug handoff compare TICKET."});
    if let Some(text)=note{out["context_note"]=json!(text);}
    if let Some(scope)=full.get("scope_note"){out["scope_note"]=scope.clone();}
    Ok(out)
}

fn verified(cfg:&Config,ticket:&str)->Result<(Value,Value),String>{
    if cfg.plug_off() || !cfg.shape_ok(){return Err("project unavailable".into());}
    let bytes=fs::read(path(cfg,ticket,"brief")?).map_err(|_|"unknown review")?;
    let brief:Value=serde_json::from_slice(&bytes).map_err(|_|"invalid brief")?;
    if digest(&brief)!=ticket{return Err("brief changed".into());}
    let ctx=&brief["context"];
    let full=super::catchup::filtered(cfg,&brief["query"],true)?;
    if digest(&full)!=brief["evidence"] || context(cfg,ctx["artifact"].as_str().unwrap_or(""))?!=*ctx{
        return Err("evidence or project changed, start again".into());
    }
    Ok((brief,full))
}

pub fn bound()->Option<String>{
    std::env::var_os("ENTRYPLUG_BLIND_TICKET").map(|s|s.to_string_lossy().into_owned())
}

// The receiver's process may only read its own brief. Other clients are unaffected.
pub fn brief(cfg:&Config,ticket:&str)->Result<Value,String>{
    let (brief,full)=verified(cfg,ticket)?;
    if path(cfg,ticket,"seal")?.exists(){return Err("review already sealed".into());}
    let (blind,note)=blind_turns(&full["turns"]);
    let mut out=json!({"owner_turns":blind,"focus":brief["focus"],"context":brief["context"],"ticket":ticket});
    if let Some(text)=note{out["context_note"]=json!(text);}
    if let Some(scope)=full.get("scope_note"){out["scope_note"]=scope.clone();}
    Ok(out)
}

fn compare(cfg:&Config,ticket:&str)->Result<Value,String>{
    let mut verdict=String::new();
    io::stdin().take(32769).read_to_string(&mut verdict).map_err(|_|"expected UTF-8 judgment on stdin")?;
    if verdict.trim().is_empty() || verdict.len()>32768{return Err("missing or oversized judgment".into());}
    // A reviewer may take minutes to write. Read the project only after stdin closes.
    let fresh=crate::config::load(&cfg.root)?;
    let (brief,full)=verified(&fresh,ticket)?;
    let brief_path=path(&fresh,ticket,"brief")?;
    let seal_path=path(&fresh,ticket,"seal")?;
    let archive=fresh.readable_archive()?;
    if path(cfg,ticket,"seal").is_ok_and(|p|p!=seal_path && p.exists()){
        return Err("already reviewed or seal unavailable".into());
    }
    let seal=json!({"ticket":ticket,"sha256":sha256_hex(verdict.trim().as_bytes()),"sealed":chrono::Utc::now().to_rfc3339()});
    let seal_bytes=seal.to_string();
    runtime::publish_if(&seal_path,seal_bytes.as_bytes(),false,||Ok(()))
        .map_err(|_|"already reviewed or seal unavailable")?;
    // Check once more before revealing. A change invalidates the attempt.
    let current=crate::config::load(&cfg.root)?;
    let (current_brief,current_full)=verified(&current,ticket)?;
    let current_seal=path(&current,ticket,"seal")?;
    if path(&current,ticket,"brief")?!=brief_path || current_seal!=seal_path
        || current.readable_archive()?!=archive
        || current_brief!=brief || current_full!=full
        || fs::read(&current_seal).ok().as_deref()!=Some(seal_bytes.as_bytes())
    {
        return Err("evidence or project changed, start again".into());
    }
    Ok(json!({"focus":brief["focus"],"receipt":seal,"peer_evidence":full,
        "next":"Compare by source. Record agreements, disagreements and the observation that would change your view."}))
}

pub fn run(cfg:&Config,args:&[String])->i32{
    let result=match args.split_first(){
        Some((name,tail)) if name=="open"=>open(cfg,tail),
        Some((name,[ticket])) if name=="compare"=>compare(cfg,ticket),
        _=>Err("expected open --topic T --focus F or compare TICKET".into()),
    };
    match result {Ok(v)=>{println!("{v}");0},Err(e)=>{eprintln!("handoff: {e}");1}}
}
