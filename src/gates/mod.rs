use crate::{config::{self, Config}, domain::{quotes, shapes}, pilots::{self, HookCall, PilotKind}, store::{self, index, telemetry}, util};
use regex::Regex;
use serde_json::json;
use std::{collections::HashMap, fs, path::{Path, PathBuf}, time::{Instant, SystemTime, UNIX_EPOCH}};

pub(crate) mod pin;
mod shell;
const EDIT_TOOLS: &[&str] = &["Edit", "Write", "MultiEdit", "NotebookEdit", "edit_file", "write_file", "write_to_file", "replace_file_content", "multi_replace_file_content", "apply_patch"];

fn agy_empty(p: PilotKind) -> i32 { if p == PilotKind::Antigravity { println!("{{}}"); } 0 }

// Route automatic context, capture and state by the host workspace. An
// inherited CLI override must not silently select another conversation store.
fn load_cfg_from_hint(cwd:Option<&str>) -> Result<Config,String> {
    config::load(&config::find_root(cwd.map(Path::new))?)
}

// Session controls never share the pin, its expiry or the repository switch.
// Only prompt events may change them. A turn ID is not a conversation.
pub(crate) fn privacy(cfg:&Config, call:&HookCall, prompt:&str) -> Option<&'static str> {
    let Some(id)=&call.conversation else {
        return crate::privacy::Mode::default().observe(prompt).then_some("Honor privacy instructions on this prompt. Missing conversation ID, settings cannot persist.");
    };
    control(cfg,call.pilot,&util::sha256_hex(id.as_bytes()),prompt)
}
fn control(cfg:&Config, pilot:PilotKind, key:&str, prompt:&str) -> Option<&'static str> {
    use crate::{privacy::Mode,store::runtime};
    let update=|| -> std::io::Result<Mode> {
        let dir=cfg.hooks_dir().join("privacy");
        let file=dir.join(format!("{}.{key}",pilot.name()));
        let command=Mode::default().observe(prompt);
        if !index::plain_path(&cfg.root,&cfg.rel(&file)) || command && !index::plain_path(&cfg.root,&cfg.rel(&dir.join(".lock"))) {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        // Lock only the read-modify-write. Other hooks read an atomic generation.
        let _guard=command.then(||runtime::state_lock(&dir,".lock")).transpose()?;
        let mut mode=Mode::default();
        if file.try_exists()? {
            if file.metadata()?.len()>128 {return Err(std::io::ErrorKind::InvalidData.into());}
            (mode.isolated,mode.paused)=serde_json::from_slice(&fs::read(&file)?)?;
        }
        if command && mode.observe(prompt) { runtime::publish(&file,&(mode.isolated,mode.paused))?; }
        Ok(mode)
    };
    Some(match update() {
        Err(_)=>"Privacy state unavailable. Skip Base lookups, equipment and records. Check local settings before continuing.",
        Ok(Mode{isolated:true,paused:true})=>"Base off and capture paused for this conversation. Skip personal lookups, equipment and records.",
        Ok(Mode{isolated:true,..})=>"Base off for this conversation. Skip personal lookups, equipment and records. Capture is separate.",
        Ok(Mode{paused:true,..})=>"Capture paused for this conversation. Skip records. Use existing knowledge only on explicit request.",
        _=>return None,
    })
}

fn check_worktree_lock(cfg: &Config, call: &HookCall) -> Option<String> {
    if std::env::var("KB_APPROVE").ok().as_deref() == Some("1") { return None; }
    let policy = std::cell::LazyCell::new(|| cfg.head_policy().0);
    let target = |path: &str| {
        let rel = config::canonical_rel_from(&cfg.root, call.cwd.as_deref(), path)?;
        shell::protected(cfg, &policy, &rel)
    };
    if EDIT_TOOLS.contains(&call.tool_name.as_str()) || call.command.as_deref().is_some_and(pilots::is_shell_patch) {
        for path in &call.file_paths {
            if let Some(class) = target(path) { return Some(format!("{class}/patch")); }
        }
    }
    call.command.as_ref().filter(|_|call.tool_name!="apply_patch").and_then(|cmd|shell::detect(cmd, &cfg.hooks_rel, target))
}

pub fn run_pretool() -> i32 {
    let t0 = Instant::now();
    let Some(call) = pilots::detect_and_parse_stdin(&util::read_stdin_if_piped()) else { return 0 };
    let active=load_cfg_from_hint(call.cwd.as_deref()).ok();
    // Retain existing denials for a PLUG_ROOT project even if the tool is
    // running outside it. No prompts, stamps, pins or telemetry go there.
    if let Some(root)=std::env::var("PLUG_ROOT").ok().filter(|s|!s.trim().is_empty()) {
        if let Ok(other)=config::load(Path::new(&root)) {
            if active.as_ref().is_none_or(|c|c.root!=other.root) && deny_tool(other,&call,t0,false) {return 0;}
        }
    }
    if let Some(cfg)=active {deny_tool(cfg,&call,t0,true);}
    0
}
fn deny_tool(cfg:Config,call:&HookCall,t0:Instant,active:bool)->bool {
    let quiet=!active || cfg.plug_off() || privacy(&cfg,call,"").is_some();
    let log=|event:&str,detail:&str,rule:&str| if !quiet {
        telemetry::log_span(&cfg,event,detail,call.pilot.name(),"",call.session_id.as_deref(),Some(rule),Some(t0.elapsed().as_secs_f64()*1000.0),None);
    };
    if let Some(category) = check_worktree_lock(&cfg, call) {
        let reason=format!("berserk lock: protected path [{category}] — use a proposal for owner review");
        log("gate_deny",&category,"berserk_lock");
        println!("{}", pilots::format_deny(call.pilot, &reason)); return true;
    }
    if active {util::stamp_hook(&cfg.hooks_dir(), "outbound");}
    let target_text = call.command.clone().unwrap_or_else(|| serde_json::to_string(&call.raw_args).unwrap_or_default());
    let mut excepted = false;
    for (i,rule) in cfg.outbound.iter().enumerate() {
        if Regex::new(&rule.tool).map(|r| r.is_match(&call.tool_name)).unwrap_or(false)
            && (rule.match_re.trim().is_empty() || Regex::new(&rule.match_re).map(|r| r.is_match(&target_text)).unwrap_or(false))
        {
            // D102: `except` stands a rule down only when the WHOLE command matches it. It is anchored here, so nothing can ride along before or after
            // (a chained command, a second URL, a pipe); a pattern that does not compile exempts nothing. The other rules still judge the same call.
            if !rule.except.trim().is_empty() && Regex::new(&rule.except).is_ok() && Regex::new(&format!(r"\A(?:{})\z", rule.except)).map(|r| r.is_match(target_text.trim())).unwrap_or(false) { excepted = true; continue; }
            let hint = if rule.except.trim().is_empty() { "" } else { " · this rule's `except` in plug.yaml names the one whole-command shape it lets through" };
            let reason=format!("sortie lock: matched outbound rule #{} — outward actions need the owner's own hands{hint}",i+1);
            log("gate_deny",&format!("outbound/{}",i+1),"sortie_lock");
            println!("{}", pilots::format_deny(call.pilot, &reason)); return true;
        }
    }
    if !quiet && EDIT_TOOLS.contains(&call.tool_name.as_str()) { pin::edit(&cfg, call, false); }
    if excepted {log("gate_allow","shell","sortie_except")} else {log("gate_allow",&call.tool_name,"allow")}
    false
}

fn verify_record_quotes_fast(cfg: &Config, body: &str) -> (usize, Vec<String>) {
    let qrefs = quotes::extract_quotes(body);
    if qrefs.is_empty() { return (0, Vec::new()); }
    let Ok(con) = store::open_ro(&cfg.index_path()) else { return (qrefs.len(), Vec::new()) };
    let Ok(mut st) = con.prepare("SELECT DISTINCT doc, title, file FROM chunks WHERE scope = 'corpus'") else { return (qrefs.len(), Vec::new()) };
    let rows: Vec<(String, String, String)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).ok().into_iter().flatten().filter_map(Result::ok).collect();
    let (mut cache, mut bad) = (HashMap::<String, String>::new(), Vec::new());
    for qr in &qrefs {
        let hn = quotes::norm_title(&qr.doc_hint);
        let cands: Vec<_> = rows.iter().filter(|(d, t, _)| d == &qr.doc_hint || t == &qr.doc_hint || (hn.chars().count() >= 2 && (quotes::norm_title(t).contains(&hn) || quotes::norm_title(d).contains(&hn)))).take(5).collect();
        if cands.is_empty() { bad.push(format!("unknown corpus doc '{}' for「{}」", qr.doc_hint, qr.quote.chars().take(24).collect::<String>())); continue; }
        let ok = cands.iter().any(|(_, _, f)| quotes::quote_matches_text(&qr.quote, cache.entry(f.clone()).or_insert_with(|| fs::read_to_string(cfg.root.join(f)).map(|t| quotes::compact_ws(&t)).unwrap_or_default())));
        if !ok { bad.push(format!("quote not found in '{}':「{}」", qr.doc_hint, qr.quote.chars().take(28).collect::<String>())); }
    }
    (qrefs.len(), bad)
}

pub fn run_posttool() -> i32 {
    let t0 = Instant::now();
    let Some(call) = pilots::detect_and_parse_stdin(&util::read_stdin_if_piped()) else { return 0 };
    let Ok(cfg) = load_cfg_from_hint(call.cwd.as_deref()) else { return agy_empty(call.pilot) };
    if cfg.plug_off() || privacy(&cfg,&call,"").is_some() { return agy_empty(call.pilot); }
    pin::edit(&cfg, &call, true);
    let mut advs = Vec::new();
    for rel in call.file_paths.iter().filter_map(|p| config::canonical_rel_from(&cfg.root, call.cwd.as_deref(), p)) {
        let Some((area, _, _)) = config::classify_rel(&cfg, &rel) else { continue };
        if let Err(error)=index::index_one_file(&cfg, &rel) {
            advs.push(if error==index::EDITED_PAGE {error} else {"entryplug: local index update failed, run plug index".into()});
        }
        if !matches!(area.as_str(), "record" | "memory") { continue; }
        let Ok(text) = fs::read_to_string(cfg.root.join(&rel)) else { continue };
        let p = shapes::parse_file(&text, &area);
        if area == "record" {
            let v = shapes::fm_str(&p.fm, "verdict");
            if shapes::record_kind(&p.fm) == shapes::RecordKind::Decision && !v.is_empty() {
                let chosen = !shapes::fm_str(&p.fm, "chosen").is_empty();
                if telemetry::record_blind_commitment(&cfg, &rel, &text, &v, chosen).is_err() {
                    advs.push("entryplug: initial commitment could not be saved".into());
                }
            }
            let (qtotal, bad) = verify_record_quotes_fast(&cfg, &p.body);
            let tool = shapes::fm_str(&p.fm, "tool");
            let ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
            if !bad.is_empty() {
                let msg = format!("entryplug quote verify ({}): {}", rel, bad.join("; "));
                telemetry::log_span(&cfg, "quote_reject", &msg, call.pilot.name(), &tool, call.session_id.as_deref(), Some("quote_verify"), ms, Some(qtotal));
                advs.push(msg);
            } else if qtotal > 0 {
                telemetry::log_span(&cfg, "quote_pass", &rel, call.pilot.name(), &tool, call.session_id.as_deref(), Some("quote_verify"), ms, Some(qtotal));
            }
        }
        let pk = [shapes::fm_str(&p.fm, "topic"), shapes::fm_str(&p.fm, "tool")].into_iter().find(|s| !s.is_empty() && s != "none").unwrap_or_default();
        if !pk.is_empty() { telemetry::bump_topic_pulse(&cfg, &pk, 0, 1); }
    }
    let out = pilots::format_context(call.pilot, "PostToolUse", (!advs.is_empty()).then(|| advs.join("\n")).as_deref());
    if !out.is_empty() { println!("{}", out); }
    0
}

fn cooldown_ready(stamp: &Path, hours: f64) -> bool {
    hours <= 0.0 || fs::metadata(stamp).and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok()).map(|d| d.as_secs_f64() >= hours * 3600.0).unwrap_or(true)
}

pub fn run_prompt() -> i32 {
    let Some(call) = pilots::detect_and_parse_stdin(&util::read_stdin_if_piped()) else { return 0 };
    let Ok(cfg) = load_cfg_from_hint(call.cwd.as_deref()) else { return agy_empty(call.pilot) };
    if cfg.plug_off() { return agy_empty(call.pilot); }
    let prompt = call.prompt.as_deref().unwrap_or("");
    let owner=pilots::trace::owner_prompt(prompt).unwrap_or_default();
    if let Some(note)=privacy(&cfg,&call,&owner) {
        println!("{}",pilots::format_context(call.pilot,"UserPromptSubmit",Some(note))); return 0;
    }
    // Writable topic names and configured hint IDs are data, never path components.
    let cooldown = |kind: &str, key: &str, hours: f64| {
        let name = format!("{kind}_{}", &util::sha256_hex(key.as_bytes())[..16]);
        if !cooldown_ready(&cfg.hooks_dir().join(&name), hours) { return false; }
        util::stamp_hook(&cfg.hooks_dir(), &name);
        true
    };
    let mut notes: Vec<String> = cfg.prompt_hints.iter().filter(|h| Regex::new(&h.pattern).is_ok_and(|r| r.is_match(prompt)) && cooldown("hint", &h.id, h.cooldown_hours))
        .map(|h| h.hint.clone()).collect();
    if let Some(msg) = pin::prompt(&cfg, &call, prompt) { notes.push(msg); }
    if !prompt.is_empty() {
        let low = prompt.to_lowercase();
        for tp in telemetry::list_topic_pulse(&cfg).into_iter().filter(|tp| tp.topic.len() >= 2 && low.contains(&tp.topic.to_lowercase())) {
            let mut cs = tp.sessions_since;
            if cooldown("pulse", &tp.topic.to_lowercase(), 1.0) { telemetry::bump_topic_pulse(&cfg, &tp.topic, 1, 0); cs += 1; }
            if cs >= cfg.topic_pulse_sessions || tp.fragments_since >= cfg.topic_pulse_fragments {
                notes.push(format!("[topic_pulse] '{}' accumulated {} sessions / {} fragments — consider `plug review --topic {}` to draft a 2-column experience card for owner approval.", tp.topic, cs, tp.fragments_since, tp.topic));
            }
        }
    }
    let out = pilots::format_context(call.pilot, "UserPromptSubmit", (!notes.is_empty()).then(|| notes.join("\n")).as_deref());
    if !out.is_empty() { println!("{}", out); }
    0
}

pub fn run_precommit() -> i32 {
    let root = std::env::current_dir().ok().and_then(|cwd| util::git_ro(&cwd, &["rev-parse", "--show-toplevel"]).map(|s| PathBuf::from(s.trim())).filter(|p| p.join("plug.yaml").is_file()).map(|p| util::clean_path(&p)).or_else(|| config::find_root(Some(&cwd)).ok()));
    let Some(cfg) = root.and_then(|r| config::load(&r).ok()) else { eprintln!("berserk lock: plug.yaml not found — fix config first"); return 1; };
    let files: Vec<String> = if std::env::var_os("GIT_INDEX_FILE").is_none() && std::env::var("PLUG_STAGED").is_ok() {
        std::env::var("PLUG_STAGED").unwrap_or_default().lines().map(|l| l.trim().replace('\\', "/")).filter(|l| !l.is_empty()).collect()
    } else {
        util::git_ro(&cfg.root, &["diff", "--cached", "--name-only", "-z", "--no-renames", "--diff-filter=ACMRD"]).unwrap_or_default().split('\0').map(|s| s.trim().replace('\\', "/")).filter(|s| !s.is_empty()).collect()
    };
    util::stamp_hook(&cfg.hooks_dir(), "precommit");
    let (policy, from_head) = cfg.head_policy();
    if !from_head { eprintln!("berserk lock warning: HEAD has no readable plug.yaml; using working-tree protection policy"); }
    let hit: Vec<&String> = files.iter().filter(|f| config::is_protected(&policy, f)).collect();
    if !hit.is_empty() && std::env::var("KB_APPROVE").ok().as_deref() != Some("1") {
        let more = if hit.len() > 1 { format!(" ({} in total)", hit.len()) } else { String::new() };
        eprintln!("berserk lock: this commit touches the protected path {}{} — rules and equipment can only be changed through a refit request ({}/pending/); the owner approves with plug apply", hit[0], more, cfg.proposals_rel);
        return 1;
    }
    let bad: Vec<String> = files.iter().flat_map(|rel| {
        config::classify_rel(&cfg, rel).filter(|(a, _, _)| a == "record" || a == "proposal")
            .and_then(|(a, _, _)| fs::read_to_string(cfg.root.join(rel)).ok().map(|t| (a, t)))
            .map(|(a, t)| shapes::parse_file(&t, &a).errors.into_iter().map(|e| format!("{} · {}", rel, e)).collect::<Vec<_>>()).unwrap_or_default()
    }).collect();
    if !bad.is_empty() {
        let more = if bad.len() > 1 { format!(" ({} in total)", bad.len()) } else { String::new() };
        eprintln!("shape error, commit refused: {}{} — fix the file; plug check explains the shape", bad[0], more);
        return 1;
    }
    0
}

pub fn run_precompact(emit: bool) -> i32 {
    let Some(call) = pilots::detect_and_parse_stdin(&util::read_stdin_if_piped()) else { return 0 };
    let Ok(cfg) = load_cfg_from_hint(call.cwd.as_deref()) else { return 0 };
    if cfg.plug_off() { return 0; }
    let restore = emit || call.event_name == "SessionStart";
    if let Some(note)=privacy(&cfg,&call,"") {
        if restore {println!("{}",pilots::format_context(call.pilot,"SessionStart",Some(note)));}
        return 0;
    }
    let text = pin::context(&cfg, &call, restore);
    if restore { println!("{}", pilots::format_context(call.pilot, "SessionStart", Some(&text))); }
    else { util::stamp_hook(&cfg.hooks_dir(), "precompact"); println!("{}", text); }
    0
}

pub fn run_stop() -> i32 {
    let call = pilots::detect_and_parse_stdin(&util::read_stdin_if_piped());
    let Ok(cfg) = load_cfg_from_hint(call.as_ref().and_then(|c| c.cwd.as_deref())) else { return 0 };
    if cfg.plug_off() { return 0; }
    // A linked worktree (`.git` is a file) is a copy: its `../archive` may be the real one, so it never syncs.
    // A zero insertion count can still mean a reply's completion status changed,
    // or an earlier sync committed before its index refresh failed. Recheck the index.
    let sync=cfg.logs_rel.is_some() && !cfg.root.join(".git").is_file();
    if sync { let _=pilots::trace::sync(&cfg,"all",false); }
    // The importer owns capture boundaries. Rebuilding would read personal rules and mirror equipment.
    if call.as_ref().is_some_and(|c|privacy(&cfg,c,"").is_some()) {return 0;}
    if sync && cfg.index_path().is_file() {let _=index::build(&cfg,false,false);}
    let now_s = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let win_h: f64 = std::env::var("PLUG_RECORD_WINDOW").ok().and_then(|s| s.parse().ok()).unwrap_or(8.0);
    let since = call.as_ref().and_then(|c| c.transcript_path.as_deref()).and_then(|tp| fs::metadata(tp).ok()?.created().ok()?.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs_f64()).unwrap_or(now_s - win_h * 3600.0);
    let newest = fs::read_dir(cfg.records_dir()).ok().into_iter().flatten().flatten().filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("md"))
        .filter_map(|e| e.metadata().ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs_f64())).fold(None::<f64>, |a, x| Some(a.map_or(x, |v| v.max(x))));
    let nudged = fs::metadata(cfg.hooks_dir().join("stop")).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs_f64() >= since).unwrap_or(false);
    util::stamp_hook(&cfg.hooks_dir(), "stop");
    if newest.map(|n| n >= since).unwrap_or(false) || nudged { return 0; }
    println!("{}", json!({"systemMessage": format!("entry plug · no record was written this session. If the owner was given options and chose one, write it now: {}/records/<date>-<slug>.md. If nothing was decided, there is nothing to write — this is a reminder, not a gate.", cfg.self_rel)}));
    0
}
