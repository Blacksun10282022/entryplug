use crate::cmd::{check, init};
use crate::config::{self, Config};
use crate::domain::diff::{self, ProposalPatch};
use crate::domain::shapes;
use crate::store::index;
use crate::util;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

const AGENT_ENV: &[&str] = &["CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT", "CLAUDE_CODE_SSE_PORT", "CLAUDE_CODE_SESSION_ID", "CODEX_SANDBOX", "CODEX_SANDBOX_NETWORK_DISABLED", "CODEX_THREAD_ID", "CURSOR_AGENT", "AIDER_CHAT", "ANTIGRAVITY_AGENT", "ANTIGRAVITY_CONVERSATION_ID"];

fn owner_refusal(proposal: &str, owner: bool) -> Option<String> {
    if owner || std::env::var("PLUG_OWNER").ok().as_deref() == Some("1") { return None; }
    let seen: Vec<&str> = AGENT_ENV.iter().copied().filter(|k| std::env::var(k).map(|v| !v.is_empty()).unwrap_or(false)).collect();
    (!seen.is_empty()).then(|| format!(
        "apply: agent environment detected ({}) — approving or rejecting is the owner's move.\n  in a terminal:  plug apply {}\n  from the chat:  ! plug apply {} --owner\n  look first:     plug apply {} --dry-run",
        seen.join(", "), proposal, proposal, proposal
    ))
}

fn new_errors(before: &[check::Finding], after: &[check::Finding]) -> Vec<check::Finding> {
    let mut counts: HashMap<(String, String, String), usize> = HashMap::new();
    for e in before { *counts.entry((e.code.clone(), e.file.clone(), e.msg.clone())).or_insert(0) += 1; }
    let mut out = Vec::new();
    for e in after {
        let k = (e.code.clone(), e.file.clone(), e.msg.clone());
        if let Some(c) = counts.get_mut(&k).filter(|c| **c > 0) {
            *c -= 1;
            if e.code != "shape_version" { continue; }
        }
        out.push(e.clone());
    }
    out
}

type Change = (std::path::PathBuf, Option<Vec<u8>>, Option<Vec<u8>>);

fn read(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Err(e) if e.kind()==std::io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    }
}

// Publish only complete files. Creating a new archive entry must never replace
// an existing name, including one reserved after the collision check.
fn replace(path:&Path, before:Option<&[u8]>, after:Option<&[u8]>) -> std::io::Result<()> {
    let verify=|| {
        if path.is_symlink() || read(path)?.as_deref()!=before {return Err(std::io::Error::other("file changed during apply"));}
        Ok(())
    };
    let Some(data)=after else {verify()?; return fs::remove_file(path)};
    crate::store::runtime::publish_if(path,data,before.is_some(),verify)
}

fn commit(cfg:&Config, changes:&[Change], message:&str)->Result<(),String>{
    let names:Vec<_>=changes.iter().map(|(p,_,_)|cfg.rel(p)).collect();
    let run=|args:&[&str], paths:&[&str], flags:&[(&str,&str)]| {
        let argv=[&["--literal-pathspecs"][..],args,&["--"],paths].concat();
        util::git_run(&cfg.root,&argv,flags,&[]).is_ok_and(|o|o.status.success())
    };
    let all:Vec<_>=names.iter().map(String::as_str).collect();
    if !run(&["diff","--cached","--quiet"],&all,&[]) {return Err("staged proposal paths or unreadable Git index".into());}
    let (mut paths,mut added)=(Vec::new(),Vec::new());
    for ((path,_,new),name) in changes.iter().zip(&all) {
        if read(path).map_err(|e|e.to_string())?!=*new {return Err("file changed before commit".into());}
        let tracked=run(&["ls-files","--error-unmatch"],&[*name],&[]);
        if !tracked && new.is_none() {continue;}
        if !tracked {added.push(*name);}
        paths.push(*name);
    }
    // --only leaves other staged work alone. Intent-to-add is needed only for
    // newly tracked paths, so a failed commit need never reset the whole index.
    if !added.is_empty() && !run(&["add","--intent-to-add"],&added,&[]) {return Err("could not register new paths".into());}
    if run(&["commit","-q","--only","-m",message],&paths,&[("KB_APPROVE","1")]) {return Ok(());}
    if !added.is_empty() && !run(&["rm","--cached","--ignore-unmatch"],&added,&[]) {
        return Err("commit failed, inspect new paths in the Git index".into());
    }
    Err("commit failed".into())
}

pub fn run(cfg: &Config, args:&[String]) -> i32 {
    // An unknown or incomplete flag must never turn a preview or a rejection into approval.
    let mut args=args.iter().map(String::as_str);
    let (mut proposal,mut reject,mut dry,mut owner)=(None,None,false,false);
    while let Some(arg)=args.next(){
        match arg {
            "--dry-run"=>dry=true,
            "--owner"=>owner=true,
            "--reject" if reject.is_none()=>{
                reject=args.next().filter(|s|!s.trim().is_empty() && !s.starts_with("--"));
                if reject.is_none(){eprintln!("apply: --reject requires a reason");return 1;}
            }
            p if !p.starts_with('-') && proposal.is_none()=>proposal=Some(p),
            _=>{eprintln!("apply: unexpected argument");return 1;}
        }
    }
    let Some(proposal)=proposal else {eprintln!("usage: plug apply <proposal>");return 1;};
    match apply(cfg,proposal,reject,dry,owner) {
        Ok(())=>0, Err(e)=>{println!("apply: {e}");1}
    }
}

fn apply(cfg:&Config, proposal:&str, reject:Option<&str>, dry:bool, owner:bool)->Result<(),String>{
    if !dry {if let Some(r)=owner_refusal(proposal,owner){return Err(r);}}
    let ppath=cfg.root.join(proposal);
    let prel=cfg.rel(&ppath);
    if !index::plain_path(&cfg.root,&prel) || ppath.parent()!=Some(cfg.proposals_dir().join("pending").as_path())
        || !ppath.is_file() {return Err("expected a pending proposal file".into());}
    let _lock=if dry {None} else {Some(crate::store::runtime::state_lock(&cfg.kb_dir(),"apply.lock").map_err(|e|e.to_string())?)};
    let raw=fs::read_to_string(&ppath).map_err(|e|e.to_string())?;
    let name=ppath.file_name().and_then(|s|s.to_str()).ok_or("invalid proposal filename")?;
    let mut changes=Vec::<Change>::new();
    let attempt=(||->Result<_,String>{
        let mut edit=|path:&Path, before:Option<&[u8]>, after:Option<&[u8]>|->Result<(),String>{
            if !index::plain_path(&cfg.root,&cfg.rel(path)) {return Err("unsafe destination".into());}
            replace(path,before,after).map_err(|e|e.to_string())?;
            changes.push((path.to_owned(),before.map(Vec::from),after.map(Vec::from)));
            Ok(())
        };
        if let Some(reason)=reject {
            let dest=util::unique_dest(&cfg.proposals_dir().join("rejected"),name);
            if dry {println!("would reject → {}",cfg.rel(&dest));return Ok(None);}
            let next=format!("{}\n\nrejected: {} · {}\n",raw.trim_end(),util::today_iso(),reason);
            edit(&dest,None,Some(next.as_bytes()))?;
            edit(&ppath,Some(raw.as_bytes()),None)?;
            return Ok(Some((cfg.clone(),false,format!("rejected → {}",cfg.rel(&dest)))));
        }
        let parsed=diff::parse_proposal(&raw);
        if !parsed.errors.is_empty() {return Err(format!("proposal is out of shape: {}",parsed.errors.join("; ")));}
        let trel=cfg.rel(&cfg.root.join(shapes::fm_str(&parsed.fm,"target")));
        let target=cfg.root.join(&trel);
        if !index::plain_path(&cfg.root,&trel) || target==ppath || target.is_dir() {return Err("expected a regular project target".into());}
        let current=read(&target).map_err(|e|e.to_string())?;
        let base=shapes::fm_str(&parsed.fm,"base");
        if !current.as_ref().map_or(matches!(base.as_str(),"new"|"-"),|b|util::blob_short_hash(b)==base) {
            return Err("base mismatch, nothing overwritten".into());
        }
        let (action,text)=match parsed.patch.ok_or("missing patch")? {
            ProposalPatch::Retire if current.is_some()=>("retire",None),
            ProposalPatch::Retire=>return Err("missing retirement target".into()),
            ProposalPatch::FullText(s)=>(if current.is_none(){"add"}else{"replace"}, Some(s)),
            ProposalPatch::UnifiedDiff(ud)=>{
                let old=current.as_ref().and_then(|b|std::str::from_utf8(b).ok()).ok_or("diff requires an existing UTF-8 file")?;
                ("replace",Some(diff::apply_unified_diff(old,&ud)?))
            }
        };
        let retired=util::unique_dest(&target.parent().unwrap().join("retired"),target.file_name().unwrap().to_str().unwrap());
        if let Some(nc)=&text {
            println!("{}",diff::render_unified_diff(&String::from_utf8_lossy(current.as_deref().unwrap_or_default()),nc,&trel));
        } else {println!("retire: {trel} → {}",cfg.rel(&retired));}
        if dry {return Ok(None);}
        let before=check::check_repo(cfg,false,true,false);
        if text.is_none() {edit(&retired,None,current.as_deref())?;}
        let normalized=text.map(|s|s.replace("\r\n","\n"));
        edit(&target,current.as_deref(),normalized.as_deref().map(str::as_bytes))?;
        let config_change=trel.eq_ignore_ascii_case("plug.yaml");
        let next=if config_change {config::load(&cfg.root)?}else{cfg.clone()};
        let introduced=new_errors(&before.errors,&check::check_repo(&next,false,true,false).errors);
        if !introduced.is_empty() {return Err(format!("new errors:\n{}",check::format_findings(&introduced,&[])));}
        let applied=util::unique_dest(&next.proposals_dir().join("applied"),name);
        edit(&applied,None,Some(raw.as_bytes()))?;
        edit(&ppath,Some(raw.as_bytes()),None)?;
        let hash=&util::sha256_hex(raw.as_bytes())[..12];
        let git=util::git_ro(&cfg.root,&["rev-parse","--git-dir"]).is_some();
        if git {
            commit(cfg,&changes,&format!("apply: {action} {trel}\n\nProposal: {prel}\nProposal-Sha: {hash}\n"))?;
        } else if cfg.root.join(".git").exists(){return Err("Git unavailable".into());}
        let state=if git {"landed and committed"} else {"landed locally (no Git repository)"};
        Ok(Some((next,config_change,format!("{state}: {action} {trel} · proposal → {} · Proposal-Sha {hash}",cfg.rel(&applied)))))
    })();
    let (next,config_change,summary)=match attempt {
        Ok(Some(done))=>done,
        Ok(None)=>return Ok(()),
        Err(e)=>{
            let mut failed=Vec::new();
            for (path,before,after) in changes.into_iter().rev(){
                if replace(&path,after.as_deref(),before.as_deref()).is_err(){failed.push(cfg.rel(&path));}
            }
            return if failed.is_empty(){Err(e)}else{Err(format!("{e}, incomplete rollback, inspect {}",failed.join(", ")))};
        }
    };
    println!("{summary}");
    if config_change {
        let synced=init::try_sync_installed_pilots(&next).map_err(|e|format!("proposal already processed, pilot sync failed: {e}"))?;
        for (status,file) in synced {if matches!(status.as_str(),"written"|"updated"|"RE-TRUST"){println!("pilot wiring (not committed): {status} {file}");}}
    }
    index::build(&next,false,false).map_err(|e|format!("proposal already processed, index refresh failed: {e}"))?;
    Ok(())
}
