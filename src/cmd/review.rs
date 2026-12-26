pub mod recheck;
mod evidence;
mod records;
pub(super) use records::pending_dates;
mod telemetry_safe;
#[cfg(test)]
#[path = "../../tests/unit/review.rs"]
mod tests;

use crate::{
    config::Config,
    domain::shapes,
    store::{journal, telemetry},
    util,
};
use chrono::{Duration, NaiveDate};
use serde::Serialize;
use std::collections::HashMap;

#[derive(Debug, Serialize)]
struct RecordDigest {
    file: String,
    date: String,
    tool: String,
    kind: String,
    situation: String,
    verdict: String,
    outcome: String,
}

#[derive(Debug, Serialize)]
struct ObsSummary {
    gate_calls: usize,
    gate_denies: usize,
    gate_block_pct: Option<f64>,
    gate_p95_ms: Option<f64>,
    search_calls: usize,
    zero_hits: usize,
    zero_hit_pct: Option<f64>,
    search_p50_ms: Option<f64>,
    search_p95_ms: Option<f64>,
    quote_checks: usize,
    quote_pass: usize,
    quote_reject: usize,
    quote_pass_pct: Option<f64>,
    by_rule: HashMap<String, usize>,
    by_pilot: HashMap<String, usize>,
    sessions: usize,
}

#[derive(Debug, Default, Serialize)]
struct EvidenceSummary {
    active_records: usize,
    superseded_records: usize,
    active_amendments: usize,
    unresolved_active_choices: usize,
    explicit_due_active: usize,
    explicit_due_notes: usize,
    implicit_overdue_decisions: usize,
    expirations_total: usize,
    expired_rules: usize,
    rules_review_due: usize,
    expired_materials: usize,
    expired_proposals: usize,
    duplicates_total: usize,
    duplicate_proposals: usize,
    duplicate_entry_names: usize,
    duplicate_active_records: usize,
}

#[derive(Debug, Serialize)]
struct ReviewDigest {
    coverage: journal::Coverage,
    last_review: Option<String>,
    generated_at: String,
    since: String,
    topic: Option<String>,
    records_total: i64,
    recent_records: Vec<RecordDigest>,
    overdue_decisions: Vec<String>,
    topic_pulses: Vec<telemetry::TopicPulseRow>,
    memory_counts: HashMap<String, usize>,
    memory_matches: Vec<String>,
    log_days_matching: Vec<String>,
    telemetry_counts: HashMap<String, usize>,
    observability: ObsSummary,
    evidence: EvidenceSummary,
    top_zero_hits: Vec<(String, usize)>,
    top_gate_denies: Vec<(String, usize)>,
    quote_rejections: Vec<String>,
}

fn clip(s: &str, n: usize) -> String {
    let cs: Vec<char> = s.split_whitespace().collect::<Vec<_>>().join(" ").chars().collect();
    if cs.len() <= n {
        cs.into_iter().collect()
    } else {
        format!("{}…", cs[..n].iter().collect::<String>())
    }
}

fn fmt_ms(v: Option<f64>) -> String {
    v.map(|x| format!("{:.2}ms", x)).unwrap_or_else(|| "-".into())
}

fn fmt_pct(v: Option<f64>) -> String {
    v.map(|x| format!("{x:.1}%")).unwrap_or_else(|| "-".into())
}

pub(super) fn reminder_stats(cfg: &Config) -> records::RecordStats {
    let today = util::today();
    records::select_records(cfg, None, &today.to_string(), today, true).stats
}

fn parse_cutoff_day(since: &str, today: NaiveDate) -> Option<String> {
    let s = since.trim().to_ascii_lowercase();
    if let Some(day) = shapes::parse_day(&s) {
        return Some(day.to_string());
    }
    let days = if let Some(n) = s.strip_suffix('d') {
        n.parse::<i64>().unwrap_or(7).max(1)
    } else if let Some(n) = s.strip_suffix('w') {
        match n.parse::<i64>() {
            Ok(w) => w.checked_mul(7)?.max(1),
            Err(_) => 7,
        }
    } else {
        7
    };
    Duration::try_days(days)
        .and_then(|d| today.checked_sub_signed(d))
        .map(|d| d.to_string())
}

fn build_digest(
    cfg: &Config,
    cutoff_day: String,
    today: NaiveDate,
    topic: Option<&str>,
    clip_json: bool,
    coverage: journal::Coverage,
    last_review: Option<String>,
    events: &[telemetry::TelemetryEvent],
) -> ReviewDigest {
    let topic_clean = topic.map(str::trim).filter(|s| !s.is_empty());
    let tm = topic_clean.and_then(records::TopicMatcher::new);

    let sel = records::select_records(cfg, tm.as_ref(), &cutoff_day, today, clip_json);
    let mut topic_pulses = telemetry::list_topic_pulse(cfg);
    if let Some(m) = &tm {
        topic_pulses.retain(|p| m.matches_pulse(&p.topic));
    }

    let (memory_counts, memory_matches) = evidence::collect_memory(cfg, tm.as_ref());
    let log_days_matching = evidence::collect_matching_logs(cfg, &cutoff_day, tm.as_ref());
    let repo_ev = evidence::collect_repo_evidence(cfg, today);
    let tel = telemetry_safe::summarize_telemetry(events);

    let evidence = EvidenceSummary {
        active_records: sel.stats.active_records,
        superseded_records: sel.stats.superseded_records,
        active_amendments: sel.stats.active_amendments,
        unresolved_active_choices: sel.stats.unresolved_active_choices,
        explicit_due_active: sel.stats.explicit_due_active,
        explicit_due_notes: sel.stats.explicit_due_notes,
        implicit_overdue_decisions: sel.stats.implicit_overdue_decisions,
        expirations_total: repo_ev.expired_rules + repo_ev.expired_materials + repo_ev.expired_proposals,
        expired_rules: repo_ev.expired_rules,
        rules_review_due: repo_ev.rules_review_due,
        expired_materials: repo_ev.expired_materials,
        expired_proposals: repo_ev.expired_proposals,
        duplicates_total: repo_ev.duplicate_proposals + repo_ev.duplicate_entry_names + sel.stats.duplicate_active_records,
        duplicate_proposals: repo_ev.duplicate_proposals,
        duplicate_entry_names: repo_ev.duplicate_entry_names,
        duplicate_active_records: sel.stats.duplicate_active_records,
    };

    ReviewDigest {
        coverage,
        last_review,
        generated_at: util::now_iso(),
        since: cutoff_day,
        topic: topic_clean.map(String::from),
        records_total: sel.records_total,
        recent_records: sel.recent_records,
        overdue_decisions: sel.overdue_decisions,
        topic_pulses,
        memory_counts,
        memory_matches,
        log_days_matching,
        telemetry_counts: tel.telemetry_counts,
        observability: tel.observability,
        evidence,
        top_zero_hits: tel.top_zero_hits,
        top_gate_denies: tel.top_gate_denies,
        quote_rejections: tel.quote_rejections,
    }
}

fn render_text(cfg: &Config, digest: &ReviewDigest) -> String {
    let mut out = Vec::new();
    let o = &digest.observability;
    let e = &digest.evidence;
    let cap_note = if digest.records_total > records::RECENT_LIMIT as i64 {
        format!(
            " (newest {} of {} in the window; query the index or narrow --since for the rest)",
            records::RECENT_LIMIT, digest.records_total
        )
    } else {
        String::new()
    };
    out.push(format!(
        "# EntryPlug Dual-Loop Review Digest · since {}{}\n\n## Loop A — About Owner\n- Active records: {}{}",
        digest.since,
        digest.topic.as_ref().map(|t| format!(" · topic: {}", t)).unwrap_or_default(),
        digest.recent_records.len(),
        cap_note
    ));
    for r in digest.recent_records.iter().take(15) {
        out.push(format!(
            "  - {} `{}` [{}|{}] {} → {}",
            r.date,
            r.file,
            r.tool,
            r.kind,
            clip(&r.situation, 60),
            clip(&r.verdict, 60)
        ));
    }
    for d in digest.overdue_decisions.iter().take(10) {
        out.push(format!("  - [overdue] {}", clip(d, 140)));
    }
    if digest.overdue_decisions.len() > 10 {
        out.push(format!("  - [overdue] ... +{} more", digest.overdue_decisions.len() - 10));
    }
    for tp in digest.topic_pulses.iter().take(10) {
        let hot = if tp.sessions_since >= cfg.topic_pulse_sessions
            || tp.fragments_since >= cfg.topic_pulse_fragments
        {
            " [HOT]"
        } else {
            ""
        };
        out.push(format!(
            "  - [pulse] {}: {}s/{}f{}",
            tp.topic, tp.sessions_since, tp.fragments_since, hot
        ));
    }
    out.push(format!(
        "- Shared memory: verified={}, unverified={}, caution={}",
        digest.memory_counts.get("verified").copied().unwrap_or(0),
        digest.memory_counts.get("unverified").copied().unwrap_or(0),
        digest.memory_counts.get("caution").copied().unwrap_or(0)
    ));
    for m in digest.memory_matches.iter().take(12) {
        out.push(format!("  - {}", m));
    }
    if !digest.log_days_matching.is_empty() {
        out.push(format!(
            "- Matching trace logs: {}",
            digest.log_days_matching.iter().take(10).cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    out.push(format!(
        "- Evidence (machine counts): unresolved_choices={}, explicit_due={} (notes={}), implicit_overdue={}, superseded={}, amendments={}, expirations={} (rules_review_due={}), duplicates={}",
        e.unresolved_active_choices,
        e.explicit_due_active,
        e.explicit_due_notes,
        e.implicit_overdue_decisions,
        e.superseded_records,
        e.active_amendments,
        e.expirations_total,
        e.rules_review_due,
        e.duplicates_total
    ));
    out.push("\n## Loop B — About EntryPlug".into());
    out.push(format!(
        "- {}\n- Last completed review: {}",
        digest.coverage.summary(),
        digest.last_review.as_deref().unwrap_or("unknown")
    ));
    if o.gate_calls + o.search_calls + o.zero_hits + o.quote_checks == 0 {
        out.push("- No event data in this window. Rates are unavailable.".into());
        return out.join("\n");
    }
    out.push(format!(
        "- Telemetry: zero_hit={}, gate_deny={}, quote_reject={}",
        o.zero_hits, o.gate_denies, o.quote_reject
    ));
    out.push(format!(
        "- Observability: gates {}/{} denied ({}, P95 {}) · search {} calls ({} zero-hit {}, P50 {} / P95 {}) · quotes {}/{} passed ({}) · sessions {}",
        o.gate_denies,
        o.gate_calls,
        fmt_pct(o.gate_block_pct),
        fmt_ms(o.gate_p95_ms),
        o.search_calls,
        o.zero_hits,
        fmt_pct(o.zero_hit_pct),
        fmt_ms(o.search_p50_ms),
        fmt_ms(o.search_p95_ms),
        o.quote_pass,
        o.quote_checks,
        fmt_pct(o.quote_pass_pct),
        o.sessions
    ));
    for (q, n) in digest.top_zero_hits.iter().take(8) {
        out.push(format!("  - ({}x) {}", n, q));
    }
    for (d, n) in digest.top_gate_denies.iter().take(6) {
        out.push(format!("  - [deny {}x] {}", n, d));
    }
    for qr in digest.quote_rejections.iter().take(6) {
        out.push(format!("  - {}", qr));
    }
    out.push(
        "\nNext: draft <=5 items (verified wins / caution traps + EntryPlug fixes) for owner approval."
            .into(),
    );
    out.join("\n")
}

pub fn run(
    cfg: &Config,
    since: &str,
    topic: Option<&str>,
    as_json: bool,
    as_otel: bool,
    full: bool,
    mark_reviewed: bool,
) -> i32 {
    let today = util::today();
    let Some(cutoff_day) = parse_cutoff_day(since, today) else {
        eprintln!("review: invalid date range");
        return 1;
    };
    let journal::Snapshot {
        events,
        coverage,
        last_review,
    } = match journal::snapshot(cfg, &format!("{cutoff_day}T00:00:00")) {
        Ok(report) => report,
        Err(e) => {
            eprintln!("review: unable to verify telemetry coverage: {e}");
            return 1;
        }
    };
    if as_otel && !coverage.complete {
        eprintln!("Only observed spans exported. {}", coverage.summary());
    }
    if as_otel {
        println!(
            "{}",
            serde_json::to_string_pretty(&telemetry::export_otel_json(&events))
                .unwrap_or_else(|_| "{}".into())
        );
        return 0;
    }

    let topic_clean = topic.map(str::trim).filter(|s| !s.is_empty());
    let mut digest = build_digest(
        cfg,
        cutoff_day,
        today,
        topic_clean,
        as_json && !full,
        coverage,
        last_review,
        &events,
    );
    if mark_reviewed {
        match journal::mark_reviewed(cfg, since, topic_clean) {
            Ok(ts) => {
                telemetry::reset_topic_pulse(cfg, topic_clean);
                digest.last_review = Some(ts);
            }
            Err(e) => {
                eprintln!("review completion could not be confirmed: {e}");
                return 1;
            }
        }
    }
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&digest).unwrap_or_else(|_| "{}".into())
        );
        return 0;
    }

    println!("{}", render_text(cfg, &digest));
    0
}
