use crate::{config::Config, domain::shapes, store::{self, telemetry, journal}, util};
use chrono::Duration;
use serde::Serialize;
use std::{collections::{HashMap, HashSet}, fs};

#[derive(Debug, Serialize)]
struct RecordDigest { file: String, date: String, tool: String, kind: String, situation: String, verdict: String, outcome: String }
#[derive(Debug, Serialize)]
struct ObsSummary { gate_calls: usize, gate_denies: usize, gate_block_pct: f64, gate_p95_ms: Option<f64>, search_calls: usize, zero_hits: usize, zero_hit_pct: f64, search_p50_ms: Option<f64>, search_p95_ms: Option<f64>, quote_checks: usize, quote_pass: usize, quote_reject: usize, quote_pass_pct: Option<f64>, by_rule: HashMap<String, usize>, by_pilot: HashMap<String, usize>, sessions: usize }
#[derive(Debug, Serialize)]
struct ReviewDigest { coverage: journal::Coverage, last_review: Option<String>, generated_at: String, since: String, topic: Option<String>, records_total: i64, recent_records: Vec<RecordDigest>, overdue_decisions: Vec<String>, topic_pulses: Vec<telemetry::TopicPulseRow>, memory_counts: HashMap<String, usize>, memory_matches: Vec<String>, log_days_matching: Vec<String>, telemetry_counts: HashMap<String, usize>, observability: ObsSummary, top_zero_hits: Vec<(String, usize)>, top_gate_denies: Vec<(String, usize)>, quote_rejections: Vec<String> }

fn clip(s: &str, n: usize) -> String { let cs: Vec<char> = s.split_whitespace().collect::<Vec<_>>().join(" ").chars().collect(); if cs.len() <= n { cs.into_iter().collect() } else { format!("{}…", cs[..n].iter().collect::<String>()) } }
fn pct(num: usize, den: usize) -> f64 { if den == 0 { 0.0 } else { ((num as f64 / den as f64) * 1000.0).round() / 10.0 } }
fn fmt_ms(v: Option<f64>) -> String { v.map(|x| format!("{:.2}ms", x)).unwrap_or_else(|| "-".into()) }

pub fn run(cfg: &Config, since: &str, topic: Option<&str>, as_json: bool, as_otel: bool, full: bool, mark_reviewed: bool) -> i32 {
    let s = since.trim().to_lowercase();
    let days = s.strip_suffix('d').and_then(|n| n.parse::<i64>().ok()).or_else(|| s.strip_suffix('w').and_then(|n| n.parse::<i64>().ok()).map(|w| w * 7)).unwrap_or(7).max(1);
    let Some(cutoff_day) = Duration::try_days(days).and_then(|d|util::today().checked_sub_signed(d)).map(|d|d.to_string()) else { eprintln!("review: invalid date range"); return 1 };
    let journal::Snapshot { events, coverage, mut last_review } = match journal::snapshot(cfg,&format!("{cutoff_day}T00:00:00")) {
        Ok(report) => report, Err(e) => { eprintln!("review: unable to verify telemetry coverage: {e}"); return 1; }
    };
    if as_otel && !coverage.complete { eprintln!("Only observed spans exported. {}", coverage.summary()); }
    if as_otel { println!("{}", serde_json::to_string_pretty(&telemetry::export_otel_json(&events)).unwrap_or_else(|_| "{}".into())); return 0; }

    let topic_low = topic.map(|t| t.to_lowercase());
    let (mut recent_records, mut overdue_decisions, mut records_total) = (Vec::new(), Vec::new(), 0i64);
    if let Ok(con) = store::open_ro(&cfg.index_path()) {
        records_total = con.query_row("SELECT COUNT(*) FROM records WHERE superseded_by = '' AND date >= ?1", [&cutoff_day], |r| r.get(0)).unwrap_or(0);
        if let Ok(mut st) = con.prepare("SELECT file, date, tool, kind, situation, verdict, outcome, topic FROM records WHERE superseded_by = '' AND date >= ?1 ORDER BY date DESC, file DESC LIMIT 120") {
            for (file, date, tool, kind, sit, verdict, outcome, rt) in st.query_map([&cutoff_day], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, String>(6)?, r.get::<_, String>(7)?))).ok().into_iter().flatten().filter_map(Result::ok) {
                if topic_low.as_ref().map(|tl| format!("{} {} {} {} {}", file, tool, sit, verdict, rt).to_lowercase().contains(tl)).unwrap_or(true) {
                    let (sit, verdict) = if as_json && !full { (clip(&sit, 240), clip(&verdict, 240)) } else { (sit, verdict) };
                    recent_records.push(RecordDigest { file, date, tool, kind, situation: sit, verdict, outcome });
                }
            }
        }
        if let Ok(mut st) = con.prepare("SELECT file, due, situation FROM records WHERE kind='decision' AND due != '' AND due <= ?1 AND outcome = '' AND superseded_by = '' ORDER BY due ASC") { overdue_decisions = st.query_map([util::today_iso()], |r| Ok(format!("{} (due {}): {}", r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))).ok().into_iter().flatten().filter_map(Result::ok).collect(); }
        let od = |t: &str| cfg.tools.iter().find(|x| x.name == t).and_then(|x| x.outcome_days).unwrap_or(cfg.outcome_days);
        if let Ok(mut st) = con.prepare("SELECT file, date, tool, situation FROM records WHERE kind='decision' AND due = '' AND outcome = '' AND superseded_by = '' ORDER BY date ASC") { overdue_decisions.extend(st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))).ok().into_iter().flatten().filter_map(Result::ok).filter(|(_, d, t, _)| od(t) > 0 && shapes::parse_day(d).map(|d| (util::today() - d).num_days() >= od(t)).unwrap_or(false)).map(|(f, d, _, s)| format!("{} (no outcome since {}): {}", f, d, s))); }
    }
    if let Some(tl) = &topic_low { overdue_decisions.retain(|d| d.to_lowercase().contains(tl)); }
    let mut topic_pulses = telemetry::list_topic_pulse(cfg);
    if let Some(tl) = &topic_low { topic_pulses.retain(|p| p.topic.to_lowercase().contains(tl)); }

    let (mut memory_counts, mut memory_matches, mut log_days_matching) = (HashMap::<String, usize>::new(), Vec::new(), Vec::new());
    for p in fs::read_dir(cfg.memory_dir()).ok().into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().and_then(|s| s.to_str()) == Some("md") && p.file_name().and_then(|s| s.to_str()) != Some("MEMORY.md")) {
        if let Ok(txt) = fs::read_to_string(&p) {
            let st = shapes::split_frontmatter(&txt).0.map(|f| shapes::fm_str(&f, "status")).filter(|s| !s.is_empty()).unwrap_or_else(|| "unverified".into());
            *memory_counts.entry(st.clone()).or_insert(0) += 1;
            if topic_low.as_ref().map(|tl| p.to_string_lossy().to_lowercase().contains(tl) || txt.to_lowercase().contains(tl)).unwrap_or(false) { memory_matches.push(format!("{} [{}]", cfg.rel(&p), st)); }
        }
    }
    if let Some(ldir) = cfg.logs_dir() {
        let mut files: Vec<_> = fs::read_dir(&ldir).ok().into_iter().flatten().flatten().map(|e| e.path()).collect(); files.sort();
        for p in files.into_iter().rev() {
            let n = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if n.len() != 13 || !n.ends_with(".md") || &n[..10] < cutoff_day.as_str() { continue; }
            if let Some(tl) = &topic_low { let hits = fs::read_to_string(&p).map(|t| t.to_lowercase().matches(tl).count()).unwrap_or(0); if hits > 0 { log_days_matching.push(format!("{} ({} mentions)", n, hits)); } } else { log_days_matching.push(n.into()); }
        }
    }

    let (mut telemetry_counts, mut zero_map, mut deny_map, mut quote_rejections) = (HashMap::<String, usize>::new(), HashMap::<String, usize>::new(), HashMap::<String, usize>::new(), Vec::new());
    let (mut gate_ms, mut search_ms, mut by_rule, mut by_pilot, mut sessions) = (Vec::new(), Vec::new(), HashMap::<String, usize>::new(), HashMap::<String, usize>::new(), HashSet::<String>::new());
    for ev in &events {
        *telemetry_counts.entry(ev.event.clone()).or_insert(0) += 1;
        if !ev.pilot.is_empty() { *by_pilot.entry(ev.pilot.clone()).or_insert(0) += 1; }
        if let Some(sid) = &ev.session_id { sessions.insert(sid.clone()); }
        match ev.event.as_str() {
            "zero_hit" => { *zero_map.entry(ev.detail.clone()).or_insert(0) += 1; }
            "gate_deny" => { *deny_map.entry(clip(&ev.detail, 72)).or_insert(0) += 1; if let Some(ms) = ev.latency_ms { gate_ms.push(ms); } let rk = ev.rule.clone().unwrap_or_else(|| if ev.detail.starts_with("berserk") { "berserk_lock".into() } else { "sortie_lock".into() }); *by_rule.entry(rk).or_insert(0) += 1; }
            "gate_allow" => { if let Some(ms) = ev.latency_ms { gate_ms.push(ms); } }
            "search_call" => { if let Some(ms) = ev.latency_ms { search_ms.push(ms); } }
            "quote_reject" if quote_rejections.len() < 15 => { quote_rejections.push(format!("{} · {}", &ev.ts[..10.min(ev.ts.len())], ev.detail)); }
            _ => {}
        }
    }
    let cnt = |k: &str| telemetry_counts.get(k).copied().unwrap_or(0);
    let (gate_denies, gate_calls, search_calls, zero_hits, quote_pass, quote_reject) = (cnt("gate_deny"), cnt("gate_deny") + cnt("gate_allow"), cnt("search_call"), cnt("zero_hit"), cnt("quote_pass"), cnt("quote_reject"));
    let quote_checks = quote_pass + quote_reject;
    let observability = ObsSummary { gate_calls, gate_denies, gate_block_pct: pct(gate_denies, gate_calls), gate_p95_ms: telemetry::percentile(&gate_ms, 0.95), search_calls, zero_hits, zero_hit_pct: pct(zero_hits, search_calls.max(zero_hits)), search_p50_ms: telemetry::percentile(&search_ms, 0.50), search_p95_ms: telemetry::percentile(&search_ms, 0.95), quote_checks, quote_pass, quote_reject, quote_pass_pct: (quote_checks > 0).then(|| pct(quote_pass, quote_checks)), by_rule, by_pilot, sessions: sessions.len() };
    let top_n = |m: HashMap<String, usize>, n: usize| { let mut v: Vec<_> = m.into_iter().collect(); v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0))); v.truncate(n); v };
    let (top_zero_hits, top_gate_denies) = (top_n(zero_map, 15), top_n(deny_map, 6));

    if mark_reviewed {
        match journal::mark_reviewed(cfg,since,topic) {
            Ok(ts) => { last_review=Some(ts); telemetry::reset_topic_pulse(cfg, topic); }
            Err(e) => { eprintln!("review completion could not be confirmed: {e}"); return 1; }
        }
    }
    let digest = ReviewDigest { coverage, last_review, generated_at: util::now_iso(), since: cutoff_day, topic: topic.map(String::from), records_total, recent_records, overdue_decisions, topic_pulses, memory_counts, memory_matches, log_days_matching, telemetry_counts, observability, top_zero_hits, top_gate_denies, quote_rejections };
    if as_json { println!("{}", serde_json::to_string_pretty(&digest).unwrap_or_else(|_| "{}".into())); return 0; }

    let o = &digest.observability;
    println!("# EntryPlug Dual-Loop Review Digest · since {}{}\n\n## Loop A — About Owner\n- Active records: {}{}", digest.since, digest.topic.as_ref().map(|t| format!(" · topic: {}", t)).unwrap_or_default(), digest.recent_records.len(), if digest.records_total > 120 { format!(" (newest 120 of {} in the window; query the index or narrow --since for the rest)", digest.records_total) } else { String::new() });
    for r in digest.recent_records.iter().take(15) { println!("  - {} `{}` [{}|{}] {} → {}", r.date, r.file, r.tool, r.kind, clip(&r.situation, 60), clip(&r.verdict, 60)); }
    for d in digest.overdue_decisions.iter().take(10) { println!("  - [overdue] {}", clip(d, 140)); }
    for tp in digest.topic_pulses.iter().take(10) { println!("  - [pulse] {}: {}s/{}f{}", tp.topic, tp.sessions_since, tp.fragments_since, if tp.sessions_since >= cfg.topic_pulse_sessions || tp.fragments_since >= cfg.topic_pulse_fragments { " [HOT]" } else { "" }); }
    println!("- Shared memory: verified={}, unverified={}, caution={}", digest.memory_counts.get("verified").copied().unwrap_or(0), digest.memory_counts.get("unverified").copied().unwrap_or(0), digest.memory_counts.get("caution").copied().unwrap_or(0));
    for m in digest.memory_matches.iter().take(12) { println!("  - {}", m); }
    if !digest.log_days_matching.is_empty() { println!("- Matching trace logs: {}", digest.log_days_matching.iter().take(10).cloned().collect::<Vec<_>>().join(", ")); }
    println!("\n## Loop B — About EntryPlug");
    println!("- {}\n- Last completed review: {}", digest.coverage.summary(), digest.last_review.as_deref().unwrap_or("unknown"));
    if events.is_empty() { println!("- No event data in this window. Rates are unavailable."); return 0; }
    println!("- Telemetry: zero_hit={}, gate_deny={}, quote_reject={}", o.zero_hits, o.gate_denies, o.quote_reject);
    println!("- Observability: gates {}/{} denied ({:.1}%, P95 {}) · search {} calls ({} zero-hit {:.1}%, P50 {} / P95 {}) · quotes {}/{} passed ({}) · sessions {}", o.gate_denies, o.gate_calls, o.gate_block_pct, fmt_ms(o.gate_p95_ms), o.search_calls, o.zero_hits, o.zero_hit_pct, fmt_ms(o.search_p50_ms), fmt_ms(o.search_p95_ms), o.quote_pass, o.quote_checks, o.quote_pass_pct.map(|v| format!("{:.1}%", v)).unwrap_or_else(|| "-".into()), o.sessions);
    for (q, n) in digest.top_zero_hits.iter().take(8) { println!("  - ({}x) {}", n, q); }
    for (d, n) in digest.top_gate_denies.iter().take(6) { println!("  - [deny {}x] {}", n, d); }
    for qr in digest.quote_rejections.iter().take(6) { println!("  - {}", qr); }
    println!("\nNext: draft <=5 items (verified wins / caution traps + EntryPlug fixes) for owner approval.");
    0
}
