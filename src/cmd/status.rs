use crate::{config::{self, Config}, domain::shapes, pilots::{self, PilotKind}, util};
use crate::store::{self, index, search::{self, SearchOpts}, telemetry};
use serde::Serialize;
use std::{fs,path::Path,time::Instant};

const PILOT_ONLY: &str = "(boot line for you, the pilot: never paste it, a hook or trust status, or index numbers into an answer for the owner)";

#[derive(Debug, Serialize)]
pub struct LayerStatus { pub key: String, pub label: String, pub ok: bool, pub detail: String }
#[derive(Debug, Serialize)]
pub struct StatusReport {
    pub version: &'static str,
    pub layers: Vec<LayerStatus>, pub plug_off: bool, pub due_line: Option<String>, pub review_line: Option<String>,
    pub sync_rate: f64, pub verdict: String, pub panel: String, pub exit_code: i32,
}

fn dots(label: &str, width: usize) -> String { let mut s = format!("{} ", label); while s.len() < width { s.push('.'); } s.push(' '); s }
fn mark(ok: bool) -> &'static str { if ok { "[OK]" } else { "[NG]" } }
fn layer(key: &str, label: &str, (ok, detail): (bool, String)) -> LayerStatus { LayerStatus { key: key.into(), label: label.into(), ok, detail } }

fn check_index(cfg: &Config) -> (bool, String, bool) {
    let ip = cfg.index_path();
    if !ip.is_file() { return (false, format!("{} missing — nothing can be searched", cfg.index_rel), false); }
    let con = match store::open_ro(&ip) { Ok(c) => c, Err(e) => return (false, format!("{} unreadable ({})", cfg.index_rel, e), false) };
    if !store::is_v2_schema(&con) { return (false, format!("{} needs schema v{} (run plug index --full)", cfg.index_rel, store::SCHEMA_VERSION), false); }
    // Withdrawal disables content probes, not the file and schema checks above.
    if cfg.plug_off() { return (true, format!("{} present, search disabled (.plug-off)", cfg.index_rel), true); }
    let docs: i64 = con.query_row("SELECT CAST(value AS INTEGER) FROM meta WHERE key='docs_count'", [], |r| r.get(0)).unwrap_or(0);
    let t0 = Instant::now();
    if let Err(e) = search::search(cfg, &SearchOpts { queries: vec!["entryplug".into()], scope: "all".into(), k: 3, check_stale: false, ..Default::default() }) {
        return (false, format!("{} query failed ({})", cfg.index_rel, e), false);
    }
    let base = format!("{} ({} docs, {}ms)", Path::new(&cfg.index_rel).file_name().and_then(|s| s.to_str()).unwrap_or("state.sqlite"), docs, t0.elapsed().as_millis());
    match index::stale_lag(cfg) { Some(l) => (false, format!("{} · STALE: {} (MCP reads it as is)", base, l), true), None => (true, base, true) }
}

fn check_base(cfg: &Config) -> (bool, String) {
    if cfg.plug_off() { return (cfg.self_dir().join("RULES.md").is_file(), "Base paused (.plug-off)".into()); }
    let Ok(txt) = fs::read_to_string(cfg.self_dir().join("RULES.md")) else { return (false, format!("{}/RULES.md missing", cfg.self_rel)) };
    let cnt = |d: &Path| fs::read_dir(d).ok().into_iter().flatten().flatten().filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("md")).count();
    let mut p = vec![format!("RULES {}", shapes::parse_rules(&txt).ids.len())];
    if cfg.self_dir().join("style.md").is_file() { p.push("style".into()); }
    p.push(format!("facts {}", cnt(&cfg.self_dir().join("facts"))));
    let mems = cnt(&cfg.memory_dir()); if mems > 0 { p.push(format!("memory {}", mems)); }
    p.push(format!("records {}", cnt(&cfg.records_dir())));
    (true, format!("{}/ ({})", cfg.self_rel, p.join(" · ")))
}

fn check_atfield(cfg: &Config, hook:&Path, pre_ok:bool) -> (bool, String) {
    let pre_msg = if pre_ok { "pre-commit armed" } else if !hook.exists() { "pre-commit NOT installed" } else { "pre-commit NOT plug init hook" };
    let claude = pilots::audit_pilot(cfg, PilotKind::ClaudeCode);
    let has_other = cfg.root.join(".codex/hooks.json").is_file() || cfg.root.join(pilots::AGY_PLUGIN).join("hooks.json").is_file();
    if !claude.installed && has_other { return (pre_ok, format!("no Claude deny (pretool+pre-commit active) · {}", pre_msg)); }
    if !claude.installed { return (false, format!("deny MISSING · {}", pre_msg)); }
    match claude.issues.iter().find(|s| s.contains("deny")) {
        None => (pre_ok, format!("deny written ({} rules) · {}", pilots::deny_rules(cfg).len(), pre_msg)),
        Some(iss) => (false, format!("{} · {}", iss, pre_msg)),
    }
}

fn check_worktree(cfg: &Config) -> (bool, String) {
    let mut args = vec!["-c", "core.quotePath=false", "status", "--porcelain", "-z", "--untracked-files=no", "--", "plug.yaml", "self/RULES.md", "self/style.md", "self/facts", "tools"];
    args.extend(cfg.protect.iter().filter(|p| !p.contains('*')).map(String::as_str));
    let Some(raw) = util::git_ro(&cfg.root, &args) else {
        return match fs::symlink_metadata(cfg.root.join(".git")) {
            Err(e) if e.kind()==std::io::ErrorKind::NotFound => (true, "not a git repo".into()),
            _ => (false, "Git status unavailable, protected paths not verified".into()),
        };
    };
    if raw.trim().is_empty() { return (true, "clean (protected paths match HEAD)".into()); }
    let (policy, _) = cfg.head_policy();
    let drift: Vec<String> = raw.split('\0').filter(|e| e.len() >= 4).map(|e| e[3..].trim().replace('\\', "/"))
        .filter(|p| !p.to_lowercase().ends_with("/playbooks/index.md") && config::is_protected(&policy, p)).collect();
    if drift.is_empty() { (true, "clean (protected paths match HEAD)".into()) }
    else { (false, format!("protected drift vs HEAD: {}{}", drift.iter().take(3).cloned().collect::<Vec<_>>().join(", "), if drift.len() > 3 { format!(" +{}", drift.len() - 3) } else { String::new() })) }
}

fn check_sortie(cfg: &Config) -> (bool, String) {
    if cfg.outbound.is_empty() { return (false, "no outbound list in plug.yaml".into()); }
    let audits = [PilotKind::ClaudeCode, PilotKind::Codex, PilotKind::Antigravity].map(|p| pilots::audit_pilot(cfg, p));
    let inst: Vec<_> = audits.iter().filter(|a| a.installed).collect();
    if inst.is_empty() { return (false, "no pilot hooks wired (run plug init --pilot all)".into()); }
    let probs: Vec<String> = inst.iter().flat_map(|a| a.issues.iter().cloned()).collect();
    if !probs.is_empty() { return (false, probs.join("; ")); }
    let pilots=inst.iter().map(|a| a.pilot.name()).collect::<Vec<_>>().join("+");
    (true, format!("armed ({pilots})"))
}

pub fn build_report(cfg: &Config) -> StatusReport {
    let (io, im, iu) = check_index(cfg);
    let hook = pilots::precommit_path(&cfg.root);
    let pre_ok = pilots::precommit_hook_ok(&hook);
    let berserk = if std::env::var("KB_APPROVE").ok().as_deref() == Some("1") { (false, "DISARMED (KB_APPROVE=1)".into()) }
        else if !hook.exists() { (false, "no pre-commit hook".into()) }
        else if !pre_ok { (false, "pre-commit hook is not plug init's".into()) } else { (true, "armed".into()) };
    let eq = {
        let names: Vec<&str> = cfg.tools.iter().map(|t| t.name.as_str()).collect();
        let gone: Vec<&str> = cfg.tools.iter().filter(|t| !t.dir.join("SKILL.md").is_file()).map(|t| t.name.as_str()).collect();
        let pend = fs::read_dir(cfg.proposals_dir().join("pending")).ok().into_iter().flatten().flatten().filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("md")).count();
        let mut d = format!("{} registered ({}) · {} pending", names.len(), if names.is_empty() { "none".into() } else { names.join(", ") }, pend);
        if !gone.is_empty() { d.push_str(&format!(" · MISSING: {}", gone.join(", "))); }
        (gone.is_empty(), d)
    };
    let layers = vec![
        layer("index", "LCL pressure", (io, im)), layer("base", "A10 nerve link", check_base(cfg)),
        layer("at-field", "AT-Field", check_atfield(cfg,&hook,pre_ok)), layer("berserk", "Berserk lock", berserk),
        layer("sortie", "Sortie lock", check_sortie(cfg)), layer("worktree", "Worktree", check_worktree(cfg)), layer("equipment", "Equipment bay", eq),
    ];
    let bad: Vec<&LayerStatus> = layers.iter().filter(|l| !l.ok).collect();
    let sync_rate = 100.0 * (layers.len() - bad.len()) as f64 / layers.len() as f64;
    let repo = cfg.root.file_name().and_then(|s| s.to_str()).unwrap_or("UNIT").to_uppercase();
    let plug_off = cfg.plug_off();
    let verdict = if plug_off && bad.is_empty() { "PLUG OFF — Base paused. Outbound, protected edits and pre-commit checks remain armed.".into() }
        else if bad.is_empty() { format!("SYNC RATE {:.1}% — ALL SYSTEMS NOMINAL. {}, LIFT OFF.", sync_rate, repo) }
        else { format!("SYNC RATE {:.1}% — PATTERN ORANGE: {} degraded", sync_rate, bad.iter().map(|l| l.label.as_str()).collect::<Vec<_>>().join(" · ")) };
    let stats = (!plug_off).then(|| super::review::reminder_stats(cfg));
    let due = stats.as_ref().and_then(|s| {
        let first = s.first_due.as_deref()?;
        let count = s.explicit_due_active + s.implicit_overdue_decisions;
        Some(format!("[--] {}{count} due, no outcome yet: {first} — check later records and logs before asking the owner",
            dots("Records due", 20)))
    });
    let rev = (!plug_off).then(|| {
        let mut notes: Vec<String> = Vec::new();
        let hot: Vec<String> = telemetry::list_topic_pulse(cfg).into_iter().filter(|tp| tp.sessions_since >= cfg.topic_pulse_sessions || tp.fragments_since >= cfg.topic_pulse_fragments).map(|tp| format!("{} ({}s/{}f)", tp.topic, tp.sessions_since, tp.fragments_since)).collect();
        if !hot.is_empty() { notes.push(format!("hot topics: {}", hot.join(", "))); }
        // Never reviewed but records exist counts as due too, or a new repo never gets its first nudge.
        match store::journal::last_review_ts(cfg).map(|ts|ts.and_then(|s|s.get(..10).and_then(shapes::parse_day))) {
            Err(_) => notes.push("last review time unavailable".into()),
            Ok(Some(d)) => { let days = (util::today() - d).num_days(); if days >= cfg.review_interval_days { notes.push(format!("{}d since last review", days)); } }
            Ok(None) => if stats.as_ref().is_some_and(|s| s.active_records > 0) { notes.push("never reviewed".into()); } }
        (!notes.is_empty()).then(|| format!("[--] {}{} — run `plug review`", dots("Review due", 20), notes.join(" · ")))
    }).flatten();
    let line=|i:usize|format!("{} {}{}",mark(layers[i].ok),dots(&layers[i].label,if i==4 {15} else {20}),layers[i].detail);
    let mut ls=vec![format!("ENTRY PLUG — INSERTION SEQUENCE · v{}",util::VERSION),line(0),line(1),line(2),
        format!("{:<40} {}",line(3),line(4)),line(5),line(6),
        format!("[--] {}{}",dots("plug-off",20),if plug_off {"present — Base paused across this repository. Lock policy unchanged."} else {"not present"})];
    if let Some(d) = &due { ls.push(d.clone()); }
    if let Some(r) = &rev { ls.push(r.clone()); }
    ls.push(verdict.clone());
    StatusReport { version: util::VERSION, layers, plug_off, due_line: due, review_line: rev, sync_rate, verdict, panel: ls.join("\n"), exit_code: if iu { 0 } else { 1 } }
}

pub fn run(cfg: &Config, emit: Option<&str>, as_json: bool) -> i32 {
    // Resuming a private conversation must not probe the Base or inject due records and topics.
    if let Some(target)=emit {
        let raw=util::read_stdin_if_piped();
        let event=pilots::detect_and_parse_stdin(&raw);
        let cwd=event.as_ref().and_then(|call|call.cwd.as_deref()).map(Path::new);
        // Generated startup commands carry the installation root. A moved or
        // nested workspace must not receive that project's boot information.
        if (event.is_none() && !raw.trim().is_empty()) || config::find_root(cwd).ok().as_ref()!=Some(&cfg.root) {
            if event.as_ref().map(|c|c.pilot).or_else(||PilotKind::from_str(target))==Some(PilotKind::Antigravity) {println!("{{}}");}
            return 0;
        }
        if let Some((call,note))=event.as_ref().and_then(|c|crate::gates::privacy(cfg,c,"").map(|note|(c,note))) {
            let armed=check_sortie(cfg).0 && pilots::precommit_hook_ok(&pilots::precommit_path(&cfg.root)) && check_worktree(cfg).0;
            let brief=if armed {note.into()} else {format!("PATTERN ORANGE — check local protections. {note}")};
            println!("{}",pilots::format_boot(call.pilot,&brief,&brief)); return 0;
        }
    }
    let rep = build_report(cfg);
    if as_json { println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_else(|_| "{}".into())); return rep.exit_code; }
    if let Some(target) = emit {
        let mut parts = vec![format!("entry plug boot: {}", rep.verdict)];
        parts.extend(rep.layers.iter().filter(|l| !l.ok).map(|l| format!("[NG] {}: {}", l.label, l.detail)));
        parts.extend(rep.due_line.iter().cloned()); parts.extend(rep.review_line.iter().cloned());
        println!("{}", pilots::format_boot(PilotKind::from_str(target).unwrap_or(PilotKind::ClaudeCode), &rep.panel, &format!("{} {}", parts.join(" · "), PILOT_ONLY)));
        return 0;
    }
    println!("{}", rep.panel);
    rep.exit_code
}
