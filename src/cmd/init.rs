use crate::config::Config;
use crate::pilots;
use crate::store::{index,runtime};
use crate::util;
use serde_json::{json, Value};
use std::{collections::BTreeSet,fs,io,path::{Component,Path,PathBuf}};

type Log=Vec<(String,String)>;
#[derive(Default)]
struct Plan {
    log: Log, edits: Vec<(PathBuf,Option<Vec<u8>>,Vec<u8>)>,
    hook: PathBuf, backup: Option<PathBuf>,
}
fn plain(path:&Path) -> io::Result<()> {
    for p in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let m=match p.symlink_metadata() {Ok(m)=>m,Err(e) if e.kind()==io::ErrorKind::NotFound=>break,Err(e)=>return Err(e)};
        #[cfg(windows)]
        {use std::os::windows::fs::MetadataExt; if m.file_attributes()&0x400!=0 {return Err(io::Error::other("linked configuration path"));}}
        if !(m.is_dir() || m.is_file() && p==path) {return Err(io::Error::other("linked or invalid configuration path"));}
    }
    Ok(())
}
fn bytes(path:&Path) -> io::Result<Option<Vec<u8>>> {
    plain(path)?;
    match fs::read(path) { Ok(b)=>Ok(Some(b)),Err(e) if e.kind()==io::ErrorKind::NotFound=>Ok(None),Err(e)=>Err(e) }
}
fn read(path:&Path) -> Result<Option<String>,String> {
    bytes(path).map_err(|e|format!("{}: {e}",path.display()))?.map(String::from_utf8).transpose().map_err(|_|format!("{}: invalid UTF-8",path.display()))
}
// A plan retains exactly the bytes used for the merge. A second read of a
// modified input must not become authority to publish the earlier merge.
impl Plan {
    fn put(&mut self,cfg:&Config,path:PathBuf,old:Option<String>,text:&str)->bool {
        let norm=text.replace("\r\n","\n");
        let changed=!old.as_ref().is_some_and(|s|s.replace("\r\n","\n")==norm);
        let state=if !changed {"already current"}else if old.is_some() {"updated"}else{"written"};
        self.log.push((state.into(),cfg.rel(&path)));
        if changed {self.edits.push((path,old.map(String::into_bytes),norm.into_bytes()));}
        changed
    }
    fn copy(&mut self,path:PathBuf,label:String,content:&[u8],user:bool)->Result<(),String>{
        if self.edits.iter().any(|e|e.0==path) {return Ok(());}
        let state=match bytes(&path).map_err(|e|format!("{label}: {e}"))? {
            Some(_) if !user=>"skipped (exists)", Some(b) if b==content=>"already current",
            Some(_)=>"preserved (local changes)", None=>{self.edits.push((path,None,content.to_vec()));"written"}
        };
        self.log.push((state.into(),label)); Ok(())
    }
    fn publish(mut self,cfg:&Config)->Result<Log,String> {
        index::mirror(cfg,false)?;
        let mut done=Vec::new();
        for (i,(path,old,data)) in self.edits.iter().enumerate() {
            let hook=path==&self.hook;
            let result=(||->io::Result<()>{
                if hook && hook_path(cfg).as_ref()!=Ok(path) {return Err(io::Error::other("Git hook location changed"));}
                let verify=|| if bytes(path)?==*old {Ok(())}else{Err(io::Error::other("configuration changed during update"))};
                verify()?;
                if let Some(bak)=self.backup.as_ref().filter(|_|hook) {
                    fs::hard_link(path,bak)?;
                    done.push(cfg.rel(bak));
                }
                runtime::publish_if(path,data,old.is_some(),verify)?;
                done.push(cfg.rel(path));
                #[cfg(unix)]
                if hook {use std::os::unix::fs::PermissionsExt; fs::set_permissions(path,fs::Permissions::from_mode(0o755))?;}
                Ok(())
            })();
            if let Err(e)=result {
                let pending:Vec<_>=self.edits[i..].iter().map(|e|cfg.rel(&e.0)).collect();
                return Err(format!("{}: {e}. Published {done:?}. Incomplete {pending:?} and skill mirrors. Fix and retry.",cfg.rel(path)));
            }
        }
        let dirs=index::mirror_skills(cfg).map_err(|e|format!("{e}. Published {done:?}. Skill mirrors incomplete. Fix and retry."))?;
        self.log.push(("mirrored".into(),format!("manuals → {}",dirs.join(" · "))));
        Ok(self.log)
    }
}
fn hook_tag(cmd: &str) -> Option<&str> {
    let (bin,tag)=cmd.split_once(" gate ").or_else(||cmd.split_once(" --root ").or_else(||cmd.split_once(" --root-hex ")).filter(|(_,a)|a.ends_with(" status --emit") || a.ends_with(" status --emit antigravity")).map(|(b,_)|(b,"status")))?;
    let name=bin.trim_matches('"').rsplit(['/', '\\']).next()?;
    matches!(name,"plug"|"plug.exe"|"entryplug"|"entryplug.exe").then_some(tag)
}

// Merge only generated keys. Match both flat handlers and groups with several
// handlers. A user's co-located commands, server options and custom keys survive.
fn merge(old:&mut Value, new:&Value) -> Result<(),String> {
    match (old,new) {
        (Value::Object(a),Value::Object(b))=>for (k,v) in b {
            if let Some(item)=a.get_mut(k) {
                if k=="args" && item.is_array() {
                    if !item.as_array().unwrap().iter().all(Value::is_string) {return Err("invalid MCP arguments".into());}
                    *item=v.clone();
                } else {merge(item,v)?;}
            } else {a.insert(k.clone(),v.clone());}
        }
        (Value::Array(a),Value::Array(b))=>for v in b {
            if a.contains(v) {continue;}
            let Some(cmd)=v["command"].as_str().or_else(||v["hooks"][0]["command"].as_str()) else {a.push(v.clone());continue;};
            let same=|h:&Value|h["command"].as_str().is_some_and(|c|c==cmd || hook_tag(cmd).is_some() && hook_tag(c)==hook_tag(cmd));
            if let Some(item)=a.iter_mut().find(|h|same(h) || h["hooks"].as_array().is_some_and(|hs|hs.iter().any(same))) {
                if item["hooks"].as_array().is_some_and(|hs|hs.len()>1) && item["matcher"]!=v["matcher"] {
                    item["hooks"].as_array_mut().unwrap().retain(|h|!same(h));
                    a.push(v.clone());
                } else {merge(item,v)?;}
            } else {a.push(v.clone());}
        }
        (Value::String(a),Value::String(b))=>a.clone_from(b),
        (Value::Number(_),Value::Number(_))=>{}, // preserve local timeouts
        _=>return Err("unexpected existing configuration shape".into()),
    }
    Ok(())
}
fn configure(cfg:&Config, rel:&str, desired:Value, plan:&mut Plan) -> Result<bool,String> {
    let path=cfg.root.join(rel);
    let old=read(&path)?;
    let mut existing=old.as_deref().map(serde_json::from_str).transpose()
        .map_err(|_|format!("{rel}: invalid JSON, file preserved"))?.unwrap_or_else(||json!({}));
    merge(&mut existing,&desired).map_err(|e|format!("{rel}: {e}"))?;
    Ok(plan.put(cfg,path,old,&(serde_json::to_string_pretty(&existing).unwrap()+"\n")))
}
fn hook_path(cfg:&Config)->Result<PathBuf,String>{
    let git=cfg.root.join(".git");
    plain(&git).map_err(|e|format!("{}: {e}",git.display()))?;
    let hook=pilots::precommit_path(&cfg.root);
    if hook.as_os_str().is_empty() {return Err("cannot verify Git pre-commit location".into());}
    let scope=pilots::hook_git(&cfg.root,&["config","--show-scope","--null","--get","core.hooksPath"]).map_err(|e|e.to_string())?;
    let local=scope.status.success() && (scope.stdout.starts_with(b"local\0") || scope.stdout.starts_with(b"worktree\0"));
    // A relative project-local hooksPath gives each linked checkout its own
    // hooks. Without that override the main checkout also edits the shared hook.
    let relative=local && !hook.starts_with(&git) && scope.stdout.split(|b|*b==0).nth(1).and_then(|v|std::str::from_utf8(v).ok())
        .is_some_and(|v|!v.starts_with('~') && Path::new(v).is_relative());
    let shared=!relative && (git.is_file() || git.join("commondir").exists() || git.join("worktrees").exists());
    if (!local && scope.status.code()!=Some(1)) || shared || !hook.starts_with(&cfg.root) || hook.components().any(|p|p==Component::ParentDir) {
        return Err(format!("refusing shared or external pre-commit {}. Configure a project-local core.hooksPath.",hook.display()));
    }
    // A path below the project can still belong to a nested or bare repository.
    // Check the nearest existing directory before creating any missing parents.
    plain(&hook).map_err(|e|format!("{}: {e}",hook.display()))?;
    let parent=hook.ancestors().skip(1).find(|p|p.is_dir()).filter(|p|p.starts_with(&cfg.root)).ok_or("no local pre-commit directory")?;
    let owner=|dir:&Path|pilots::hook_git(dir,&["rev-parse","--absolute-git-dir"])
        .ok().filter(|o|o.status.success() && !o.stdout.trim_ascii().is_empty()).map(|o|o.stdout)
        .ok_or_else(||format!("cannot verify Git ownership of pre-commit {}",hook.display()));
    if owner(parent)?!=owner(&cfg.root)? {
        return Err(format!("refusing pre-commit {} in another Git repository. Configure a project-local core.hooksPath.",hook.display()));
    }
    Ok(hook)
}
fn install_precommit(cfg:&Config,bin:&str,plan:&mut Plan)->Result<(),String> {
    if cfg.root.join(".git").symlink_metadata().is_err_and(|e|e.kind()==io::ErrorKind::NotFound) {
        plan.log.push(("skipped".into(),"pre-commit: not a git repo".into()));return Ok(());
    }
    let hook=hook_path(cfg)?;
    const HEAD:&str="#!/bin/sh\n# entryplug berserk lock — written by plug init.\n";
    let old=read(&hook)?;
    let mut prior=None;
    if let Some(text)=&old {
        let normal=text.replace("\r\n","\n");
        let generated=regex::Regex::new(r#"\A(?:exec "[^"\n]+" gate precommit|"[^"\n]+" gate precommit \|\| exit \$\?\nexec "\$\{0%/\*\}/(pre-commit(?:-[0-9T-]+)?\.before-entryplug)" "\$@")\n\z"#).unwrap();
        if let Some(captures)=normal.strip_prefix(HEAD).and_then(|v|generated.captures(v)) {
            if let Some(name)=captures.get(1) {
                let bak=hook.with_file_name(name.as_str());
                if read(&bak)?.is_none() {return Err("missing previous pre-commit hook".into());}
                prior=Some(name.as_str().to_string());
            }
        } else {
            if text.contains("gate precommit") || text.contains("precommit.py") {
                plan.log.push(("preserved (custom hook)".into(),cfg.rel(&hook)));return Ok(());
            }
            let bak=util::unique_dest(hook.parent().ok_or("invalid hook directory")?,"pre-commit.before-entryplug");
            #[cfg(unix)]
            let active={use std::os::unix::fs::PermissionsExt; hook.metadata().map_err(|e|e.to_string())?.permissions().mode()&0o111!=0};
            #[cfg(not(unix))]
            let active=text.starts_with("#!");
            if active {prior=Some(bak.file_name().unwrap().to_string_lossy().into_owned());}
            plan.log.push(("backed up".into(),cfg.rel(&bak)));
            plan.backup=Some(bak);
        }
    }
    plan.hook=hook.clone();
    if bin.contains(['\n','\r','"']) {return Err("invalid executable path".into());}
    let command=format!("\"{}\" gate precommit",bin.replace('\\',"\\\\").replace('$',"\\$").replace('`',"\\`"));
    let body=match prior {
        Some(name)=>format!("{command} || exit $?\nexec \"${{0%/*}}/{name}\" \"$@\"\n"),
        None=>format!("exec {command}\n"),
    };
    plan.put(cfg,hook,old,&format!("{HEAD}{body}"));
    Ok(())
}
fn install_claude(cfg: &Config, bin: &str, plan: &mut Plan) -> Result<(), String> {
    configure(cfg,".claude/settings.json",json!({"permissions":{"deny":pilots::deny_rules(cfg)},"hooks":pilots::claude_hooks_json(cfg,bin)}),plan)?;
    configure(cfg,".mcp.json",json!({"mcpServers":{"entryplug":{"command":bin,"args":["--root",util::posix_str(&cfg.root),"mcp"]}}}),plan)?;
    plan.copy(cfg.root.join("CLAUDE.md"),"CLAUDE.md".into(),pilots::CLAUDE_MD.as_bytes(),false)
}
fn install_codex(cfg: &Config, bin: &str, plan: &mut Plan) -> Result<(), String> {
    use toml_edit::{Array,DocumentMut,Item,Table};
    plan.copy(cfg.root.join("AGENTS.md"),"AGENTS.md".into(),pilots::AGENTS_MD.as_bytes(),false)?;
    pilots::codex_bin(bin)?;
    let path=cfg.root.join(".codex/config.toml");
    let old=read(&path)?;
    let mut doc=old.as_deref().unwrap_or_default().parse::<DocumentMut>().map_err(|_|".codex/config.toml: invalid TOML, file preserved")?;
    let mut table=doc.as_table_mut() as &mut dyn toml_edit::TableLike;
    for key in ["mcp_servers","entryplug"] {
        let mut item=Table::new(); item.set_implicit(true);
        table=table.entry(key).or_insert(Item::Table(item)).as_table_like_mut().ok_or("invalid MCP table in config.toml")?;
    }
    let args=["--root",&util::posix_str(&cfg.root),"mcp"].into_iter().collect::<Array>();
    for (key,mut v) in [("command",toml_edit::Value::from(bin)),("args",toml_edit::Value::from(args))] {
        if let Some(old)=table.get(key) {
            let old=old.as_value().filter(|o|match key {"command"=>o.is_str(),_=>o.as_array().is_some_and(|a|a.iter().all(|v|v.is_str()))}).ok_or("invalid MCP value")?;
            *v.decor_mut()=old.decor().clone();
        }
        table.insert(key,Item::Value(v));
    }
    if configure(cfg,".codex/hooks.json",pilots::codex_hooks_json(cfg,bin),plan)? {
        plan.log.push(("RE-TRUST".into(), "Codex hooks changed — open an interactive `codex` in this repo once and trust them on `Hooks need review`.".into()));
    }
    plan.put(cfg,path,old,&doc.to_string()); Ok(())
}
fn install_antigravity(cfg: &Config, bin: &str, plan: &mut Plan) -> Result<(), String> {
    for (rel, val) in pilots::antigravity_plugin_files(cfg, bin) { configure(cfg,&rel,val,plan)?; }
    plan.copy(cfg.root.join("AGENTS.md"),"AGENTS.md".into(),pilots::AGENTS_MD.as_bytes(),false)?;
    plan.copy(cfg.root.join("GEMINI.md"),"GEMINI.md".into(),pilots::GEMINI_MD.as_bytes(),false)
}

fn clients(cfg:&Config,bin:&str,chosen:&[&str],plan:&mut Plan)->Result<(),String>{
    if chosen.contains(&"claude-code") { install_claude(cfg,bin,plan)?; }
    if chosen.contains(&"codex") { install_codex(cfg,bin,plan)?; }
    if chosen.contains(&"antigravity") { install_antigravity(cfg,bin,plan)?; }
    Ok(())
}
pub fn try_sync_installed_pilots(cfg: &Config) -> Result<Log,String> {
    let bin=std::env::var("PLUG_BIN").unwrap_or_else(|_|pilots::current_plug_bin());
    let mut plan=Plan::default();
    // A policy edit does not install a Git hook or connect clients. The Git
    // hook reads the committed policy at runtime, so it needs no regeneration.
    let agy=format!("{}/hooks.json",pilots::AGY_PLUGIN);
    let mut chosen=Vec::new();
    for (name,path,key) in [("claude-code",".claude/settings.json","hooks"),("codex",".codex/hooks.json","hooks"),("antigravity",agy.as_str(),"sortie-lock")] {
        let Some(raw)=read(&cfg.root.join(path))? else {continue};
        let value:Value=serde_json::from_str(&raw).map_err(|_|format!("{path}: invalid JSON, file preserved"))?;
        if value[key]["PreToolUse"].as_array().into_iter().flatten().flat_map(|g|g["hooks"].as_array().into_iter().flatten())
            .filter_map(|h|h["command"].as_str()).any(|cmd|hook_tag(cmd)==Some("pretool") || cmd.strip_suffix(" gate pretool").is_some_and(|s|s.trim_matches('"')==bin)) {
            chosen.push(name);
        }
    }
    clients(cfg,&bin,&chosen,&mut plan)?;
    plan.publish(cfg)
}

pub fn run(cfg: &Config, args: &[String]) -> i32 {
    // Never let a missing selection or misspelled preview install every pilot.
    let (mut pilot,mut link_skills,mut print_only)=(None,false,false);
    let mut args=args.iter().map(String::as_str);
    while let Some(arg)=args.next() {
        match arg {
            "--print"|"--dry-run"=>print_only=true,
            "--link-skills"=>link_skills=true,
            "--pilot" if pilot.is_none()=>match args.next() {
                Some(p) if !p.starts_with('-')=>pilot=Some(p),
                _=>{eprintln!("init: --pilot requires a name");return 2;}
            },
            p if pilot.is_none() && p.starts_with("--pilot=")=>pilot=p.strip_prefix("--pilot="),
            _=>{eprintln!("init: unexpected argument {arg}. Use --print to preview.");return 2;}
        }
    }
    let bin = std::env::var("PLUG_BIN").unwrap_or_else(|_| pilots::current_plug_bin());
    let chosen: Vec<&str> = match pilot.unwrap_or("all") {
        "claude-code" | "claude" => vec!["claude-code"], "codex" => vec!["codex"], "antigravity" | "agy" => vec!["antigravity"],
        "both" => vec!["claude-code", "codex"], "all" => vec!["claude-code", "codex", "antigravity"],
        o => { eprintln!("init: unknown --pilot '{}'", o); return 1; }
    };
    let mut plan=Plan::default();
    let hook=install_precommit(cfg,&bin,&mut plan);
    if print_only {
        println!("Preview only. No files written.");
        match &hook {
            Err(e)=>println!("pre-commit blocked: {e}"),
            Ok(())=>for (state,path) in &plan.log {println!("pre-commit: {path} ({state})");}
        }
        println!("bin: {}", bin);
        if chosen.contains(&"codex") {
            if let Err(e)=pilots::codex_bin(&bin){println!("Installation blocked: {e}");return 0;}
            if util::posix_str(&cfg.root).contains(char::is_whitespace){println!("Codex startup uses an encoded workspace path to preserve whitespace.");}
        }
        if chosen.contains(&"claude-code") { println!("--- claude ---\n{}", serde_json::to_string_pretty(&pilots::claude_hooks_json(cfg, &bin)).unwrap()); }
        if chosen.contains(&"codex") { println!("--- codex ---\n{}", serde_json::to_string_pretty(&pilots::codex_hooks_json(cfg, &bin)).unwrap()); }
        if chosen.contains(&"antigravity") { for (k, v) in pilots::antigravity_plugin_files(cfg, &bin) { println!("--- {} ---\n{}", k, serde_json::to_string_pretty(&v).unwrap()); } }
        return 0;
    }
    let step = || -> Result<Log, String> {
        hook?;
        let gi_p = cfg.root.join(".gitignore");
        let old=read(&gi_p)?; let gi_old=old.as_deref().unwrap_or_default();
        let ex: BTreeSet<&str> = gi_old.lines().collect();
        let kb_top = format!("{}/", Path::new(&cfg.index_rel).components().next().map(|c| c.as_os_str().to_string_lossy().to_string()).unwrap_or_else(|| ".kb".into()));
        let mut need: Vec<String> = std::iter::once(kb_top).chain(cfg.pilots.values().filter(|ps| !ps.skills.is_empty()).map(|ps| format!("{}/", ps.skills.trim_end_matches('/')))).filter(|x| !ex.contains(x.as_str())).collect();
        need.sort(); need.dedup();
        if need.is_empty() { plan.log.push(("already current".into(), ".gitignore".into())); }
        else { let next=format!("{}{}{}\n", gi_old.trim_end_matches('\n'), if gi_old.is_empty() { "" } else { "\n" }, need.join("\n")); plan.put(cfg,gi_p,old,&next); }
        for (name, note) in [("work", "# work/\n\nProducts land here. Freely writable.\n"), ("workshop", "# workshop/\n\nDrafts before registration. Freely writable.\n")] { let path=cfg.root.join(name).join("README.md"); plan.copy(path.clone(),cfg.rel(&path),note.as_bytes(),false)?; }
        clients(cfg,&bin,&chosen,&mut plan)?;
        if link_skills {
            for pn in &chosen {
                let Some(ps) = cfg.pilots.get(*pn).filter(|p| !p.user_skills.is_empty()) else { continue };
                let home = util::home_dir();
                let base = util::expand_tilde(&ps.user_skills);
                let dir = base.strip_prefix(&home).map_err(|_| "skill location outside home")?;
                for t in &cfg.tools {
                    let src = t.dir.join("SKILL.md");
                    if cfg.is_excluded(&cfg.rel(&src)) || !src.is_file() { continue; }
                    if !index::plain_path(&cfg.root,&cfg.rel(&src)) {return Err("unsafe skill source".into());}
                    let rel = format!("{}/{}/SKILL.md", util::posix_str(dir), t.name);
                    let dst = home.join(&rel);
                    if !index::plain_path(&home, &rel) || dst.starts_with(&cfg.root) {
                        return Err("unsafe user skill location".into());
                    }
                    // Publish origin and manual-only policy before the unmodified manual.
                    let manual = fs::read(&src).map_err(|e|e.to_string())?;
                    let dir = dst.parent().ok_or("missing skill directory")?;
                    let origin = dir.join("entryplug-origin.json");
                    let data = json!({"project":cfg.root,"products":cfg.root.join("work").join(&t.name)}).to_string();
                    let mut parts=vec![(origin,data.as_bytes())];
                    if *pn=="codex" {
                        parts.push((dir.join("agents/openai.yaml"), b"policy:\n  allow_implicit_invocation: false\n"));
                    }
                    parts.push((dst.clone(),manual.as_slice()));
                    let mut conflict=false;
                    for (file,content) in &parts {
                        let current=bytes(file).map_err(|e|e.to_string())?;
                        // Never adopt an unmarked user manual, even when its text happens to match.
                        conflict |= current.as_ref().is_some_and(|old| old.as_slice()!=*content || file==&dst && !parts[0].0.exists());
                    }
                    if conflict {plan.log.push(("preserved (local changes)".into(),util::posix_str(&dst)));continue;}
                    for (file,content) in parts {plan.copy(file.clone(),util::posix_str(&file),content,true)?;}
                }
            }
        }
        plan.publish(cfg)
    };
    let log=match step(){Ok(log)=>log,Err(e)=>{eprintln!("init: {e}");return 1;}};
    for (st, p) in &log { println!("{:<16} {}", st, p); }
    println!("next: plug index → plug status → plug check --contact {}", chosen.join(" and "));
    0
}
