use crate::config::Config;
use crate::pilots;
use crate::store::{index,runtime};
use crate::util;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write};
use std::path::Path;

fn read(path:&Path) -> Result<Option<String>,String> {
    if path.is_symlink() || util::resolve_existing_or_lexical(path)!=util::normalize_lexical(path) {return Err("refusing linked configuration path".into());}
    match fs::read_to_string(path) {
        Ok(s)=>Ok(Some(s)), Err(e) if e.kind()==io::ErrorKind::NotFound=>Ok(None),
        Err(e)=>Err(format!("{}: {e}",path.display())),
    }
}
fn put(path: &Path, text: &str, log: &mut Vec<(String, String)>, cfg: &Config) -> Result<bool, String> {
    let norm = text.replace("\r\n", "\n");
    let old = read(path)?;
    if old.as_ref().is_some_and(|s|s.replace("\r\n","\n")==norm) { log.push(("already current".into(), cfg.rel(path))); return Ok(false); }
    runtime::publish_if(path,norm.as_bytes(),old.is_some(),||{
        if let Some(s)=&old {if fs::read(path)?!=s.as_bytes() {return Err(io::Error::other("configuration changed during update"));}}
        Ok(())
    }).map_err(|e|e.to_string())?;
    log.push((if old.is_some() { "updated" } else { "written" }.into(), cfg.rel(path)));
    Ok(true)
}
fn copy_if_absent(path: &Path, content: &str, log: &mut Vec<(String, String)>, cfg: &Config) -> Result<(), String> {
    if path.exists() { log.push(("skipped (exists)".into(), cfg.rel(path))); Ok(()) } else { put(path, content, log, cfg).map(|_| ()) }
}
fn hook_tag(cmd: &str) -> Option<&str> {
    let (bin,tag)=cmd.split_once(" gate ").or_else(||cmd.split_once(" --root ").filter(|(_,a)|a.ends_with(" status --emit") || a.ends_with(" status --emit antigravity")).map(|(b,_)|(b,"status")))?;
    let name=bin.trim_matches('"').rsplit(['/', '\\']).next()?;
    matches!(name,"plug"|"plug.exe"|"entryplug"|"entryplug.exe").then_some(tag)
}

// Merge only generated keys. Match both flat handlers and groups with several
// handlers. A user's co-located commands, server options and custom keys survive.
fn merge(old:&mut Value, new:&Value) -> Result<(),String> {
    match (old,new) {
        (Value::Object(a),Value::Object(b))=>for (k,v) in b {
            if let Some(item)=a.get_mut(k) {
                if k=="args" && item.is_array() {*item=v.clone();} else {merge(item,v)?;}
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
fn configure(cfg:&Config, rel:&str, desired:Value, log:&mut Vec<(String,String)>) -> Result<bool,String> {
    let path=cfg.root.join(rel);
    let mut existing=read(&path)?.map(|text|serde_json::from_str(&text)).transpose()
        .map_err(|_|format!("{rel}: invalid JSON, file preserved"))?.unwrap_or_else(||json!({}));
    merge(&mut existing,&desired).map_err(|e|format!("{rel}: {e}"))?;
    put(&path,&(serde_json::to_string_pretty(&existing).unwrap()+"\n"),log,cfg)
}
fn install_precommit(cfg: &Config, bin: &str, log: &mut Vec<(String, String)>) -> Result<(), String> {
    if !cfg.root.join(".git").exists() { log.push(("skipped".into(), "pre-commit: not a git repo".into())); return Ok(()); }
    let hook = pilots::precommit_path(&cfg.root);
    const HEAD:&str="#!/bin/sh\n# entryplug berserk lock — written by plug init.\nexec \"";
    if let Some(old)=read(&hook)? {
        let normal=old.replace("\r\n","\n");
        if !normal.strip_prefix(HEAD).and_then(|v|v.strip_suffix("\" gate precommit\n")).is_some_and(|v|!v.contains(['\n','"'])) {
            if old.contains("gate precommit") || old.contains("precommit.py") {
                log.push(("preserved (custom hook)".into(),cfg.rel(&hook))); return Ok(());
            }
            let bak=util::unique_dest(hook.parent().ok_or("invalid hook directory")?,"pre-commit.before-entryplug");
            fs::hard_link(&hook,&bak).map_err(|e|format!("cannot preserve pre-commit: {e}"))?;
            log.push(("backed up".into(),cfg.rel(&bak)));
        }
    }
    put(&hook, &format!("{HEAD}{bin}\" gate precommit\n"), log, cfg)?;
    #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).map_err(|e|e.to_string())?; }
    Ok(())
}
fn install_claude(cfg: &Config, bin: &str, log: &mut Vec<(String, String)>) -> Result<(), String> {
    configure(cfg,".claude/settings.json",json!({"permissions":{"deny":pilots::deny_rules(cfg)},"hooks":pilots::claude_hooks_json(cfg,bin)}),log)?;
    configure(cfg,".mcp.json",json!({"mcpServers":{"entryplug":{"command":bin,"args":["--root",util::posix_str(&cfg.root),"mcp"]}}}),log)?;
    copy_if_absent(&cfg.root.join("CLAUDE.md"), pilots::CLAUDE_MD, log, cfg)
}
fn install_codex(cfg: &Config, bin: &str, log: &mut Vec<(String, String)>) -> Result<(), String> {
    use toml_edit::{Array,DocumentMut,Item,Table};
    copy_if_absent(&cfg.root.join("AGENTS.md"), pilots::AGENTS_MD, log, cfg)?;
    for p in [bin, &util::posix_str(&cfg.root)] { if p.contains(' ') { log.push(("WARNING".into(), format!("Codex hooks: space in path ({})", p))); } }
    let path=cfg.root.join(".codex/config.toml");
    let mut doc=read(&path)?.unwrap_or_default().parse::<DocumentMut>().map_err(|_|".codex/config.toml: invalid TOML, file preserved")?;
    let mut table=doc.as_table_mut() as &mut dyn toml_edit::TableLike;
    for key in ["mcp_servers","entryplug"] {
        let mut item=Table::new(); item.set_implicit(true);
        table=table.entry(key).or_insert(Item::Table(item)).as_table_like_mut().ok_or("invalid MCP table in config.toml")?;
    }
    let args=["--root",&util::posix_str(&cfg.root),"mcp"].into_iter().collect::<Array>();
    for (key,mut v) in [("command",toml_edit::Value::from(bin)),("args",toml_edit::Value::from(args))] {
        if let Some(old)=table.get(key) {*v.decor_mut()=old.as_value().ok_or("invalid MCP value")?.decor().clone();}
        table.insert(key,Item::Value(v));
    }
    if configure(cfg,".codex/hooks.json",pilots::codex_hooks_json(cfg,bin),log)? {
        log.push(("RE-TRUST".into(), "Codex hooks changed — open an interactive `codex` in this repo once and trust them on `Hooks need review`.".into()));
    }
    put(&path,&doc.to_string(),log,cfg).map(|_| ())
}
fn install_antigravity(cfg: &Config, bin: &str, log: &mut Vec<(String, String)>) -> Result<(), String> {
    for p in [bin, &util::posix_str(&cfg.root)] { if p.contains(' ') { log.push(("WARNING".into(), format!("Antigravity hooks: space in path ({})", p))); } }
    for (rel, val) in pilots::antigravity_plugin_files(cfg, bin) { configure(cfg,&rel,val,log)?; }
    copy_if_absent(&cfg.root.join("AGENTS.md"), pilots::AGENTS_MD, log, cfg)?;
    copy_if_absent(&cfg.root.join("GEMINI.md"), pilots::GEMINI_MD, log, cfg)
}

pub fn sync_installed_pilots(cfg: &Config) -> Vec<(String,String)> {
    try_sync_installed_pilots(cfg).unwrap_or_else(|e|{eprintln!("init: {e}");Vec::new()})
}
pub fn try_sync_installed_pilots(cfg: &Config) -> Result<Vec<(String, String)>,String> {
    let bin = std::env::var("PLUG_BIN").unwrap_or_else(|_| pilots::current_plug_bin());
    let mut log = Vec::new();
    install_precommit(cfg, &bin, &mut log)?;
    if cfg.root.join(".claude/settings.json").is_file() { install_claude(cfg, &bin, &mut log)?; }
    if cfg.root.join(".codex/hooks.json").is_file() { install_codex(cfg, &bin, &mut log)?; }
    if cfg.root.join(pilots::AGY_PLUGIN).join("hooks.json").is_file() { install_antigravity(cfg, &bin, &mut log)?; }
    index::mirror_skills(cfg)?;
    Ok(log)
}

pub fn run(cfg: &Config, pilot: &str, link_skills: bool, print_only: bool) -> i32 {
    let bin = std::env::var("PLUG_BIN").unwrap_or_else(|_| pilots::current_plug_bin());
    let chosen: Vec<&str> = match pilot {
        "claude-code" | "claude" => vec!["claude-code"], "codex" => vec!["codex"], "antigravity" | "agy" => vec!["antigravity"],
        "both" => vec!["claude-code", "codex"], "all" => vec!["claude-code", "codex", "antigravity"],
        o => { eprintln!("init: unknown --pilot '{}'", o); return 1; }
    };
    if print_only {
        println!("bin: {}", bin);
        if chosen.contains(&"claude-code") { println!("--- claude ---\n{}", serde_json::to_string_pretty(&pilots::claude_hooks_json(cfg, &bin)).unwrap()); }
        if chosen.contains(&"codex") { println!("--- codex ---\n{}", serde_json::to_string_pretty(&pilots::codex_hooks_json(cfg, &bin)).unwrap()); }
        if chosen.contains(&"antigravity") { for (k, v) in pilots::antigravity_plugin_files(cfg, &bin) { println!("--- {} ---\n{}", k, serde_json::to_string_pretty(&v).unwrap()); } }
        return 0;
    }
    let mut log = Vec::new();
    let mut step = || -> Result<(), String> {
        install_precommit(cfg, &bin, &mut log)?;
        let gi_p = cfg.root.join(".gitignore");
        let gi_old = read(&gi_p)?.unwrap_or_default();
        let ex: BTreeSet<&str> = gi_old.lines().collect();
        let kb_top = format!("{}/", Path::new(&cfg.index_rel).components().next().map(|c| c.as_os_str().to_string_lossy().to_string()).unwrap_or_else(|| ".kb".into()));
        let mut need: Vec<String> = std::iter::once(kb_top).chain(cfg.pilots.values().filter(|ps| !ps.skills.is_empty()).map(|ps| format!("{}/", ps.skills.trim_end_matches('/')))).filter(|x| !ex.contains(x.as_str())).collect();
        need.sort(); need.dedup();
        if need.is_empty() { log.push(("already current".into(), ".gitignore".into())); }
        else { put(&gi_p, &format!("{}{}{}\n", gi_old.trim_end_matches('\n'), if gi_old.is_empty() { "" } else { "\n" }, need.join("\n")), &mut log, cfg)?; }
        for (name, note) in [("work", "# work/\n\nProducts land here. Freely writable.\n"), ("workshop", "# workshop/\n\nDrafts before registration. Freely writable.\n")] { copy_if_absent(&cfg.root.join(name).join("README.md"), note, &mut log, cfg)?; }
        if chosen.contains(&"claude-code") { install_claude(cfg, &bin, &mut log)?; }
        if chosen.contains(&"codex") { install_codex(cfg, &bin, &mut log)?; }
        if chosen.contains(&"antigravity") { install_antigravity(cfg, &bin, &mut log)?; }
        log.push(("mirrored".into(), format!("manuals → {}", index::mirror_skills(cfg)?.join(" · "))));
        if link_skills {
            for pn in &chosen {
                let Some(ps) = cfg.pilots.get(*pn).filter(|p| !p.user_skills.is_empty()) else { continue };
                let home = util::home_dir();
                let base = util::expand_tilde(&ps.user_skills);
                let dir = base.strip_prefix(&home).map_err(|_| "skill location outside home")?;
                for t in &cfg.tools {
                    let src = t.dir.join("SKILL.md");
                    if cfg.is_excluded(&cfg.rel(&src)) || !src.is_file() { continue; }
                    let rel = format!("{}/{}/SKILL.md", util::posix_str(dir), t.name);
                    let dst = home.join(&rel);
                    if !index::plain_path(&home, &rel) || dst.starts_with(&cfg.root) {
                        return Err("unsafe user skill location".into());
                    }
                    let bytes = fs::read(&src).map_err(|e|e.to_string())?;
                    fs::create_dir_all(dst.parent().unwrap()).map_err(|e|e.to_string())?;
                    let label = match fs::File::create_new(&dst) {
                        Ok(mut file) => {file.write_all(&bytes).map_err(|e|e.to_string())?; "written"}
                        Err(e) if e.kind()==io::ErrorKind::AlreadyExists => {
                            if fs::read(&dst).is_ok_and(|old|old==bytes) {"already current"}
                            else {"preserved (local changes)"}
                        }
                        Err(e) => return Err(e.to_string()),
                    };
                    log.push((label.into(),util::posix_str(&dst)));
                }
            }
        }
        Ok(())
    };
    if let Err(e) = step() { eprintln!("init: {}", e); return 1; }
    for (st, p) in &log { println!("{:<16} {}", st, p); }
    println!("next: plug index → plug status → plug check --contact {}", chosen.join(" and "));
    0
}
