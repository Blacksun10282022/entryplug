use super::ObsSummary;
use crate::store::telemetry::{self, TelemetryEvent};
use std::collections::{HashMap, HashSet};

pub(super) struct TelemetrySummary {
    pub telemetry_counts: HashMap<String, usize>,
    pub observability: ObsSummary,
    pub top_zero_hits: Vec<(String, usize)>,
    pub top_gate_denies: Vec<(String, usize)>,
    pub quote_rejections: Vec<String>,
}

fn pct(num: usize, den: usize) -> f64 {
    if den == 0 {
        0.0
    } else {
        ((num as f64 / den as f64) * 1000.0).round() / 10.0
    }
}

fn safe_ident(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()
        && t.len() <= 32
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
    .then(|| t.to_string())
}

fn known_scope(s: &str) -> Option<&'static str> {
    match s.trim().to_ascii_lowercase().as_str() {
        "tools" => Some("tools"),
        "corpus" => Some("corpus"),
        "books" => Some("books"),
        "logs" => Some("logs"),
        "memory" => Some("memory"),
        "all" => Some("all"),
        _ => None,
    }
}

fn safe_search_scope(ev: &TelemetryEvent) -> &'static str {
    if let Some(sc) = ev.rule.as_deref().and_then(known_scope) {
        return sc;
    }
    for tok in ev.detail.split_whitespace() {
        if let Some(rest) = tok.strip_prefix("scope=") {
            if let Some(sc) = known_scope(rest) {
                return sc;
            }
        }
    }
    "unknown"
}

fn safe_zero_hit_key(ev: &TelemetryEvent) -> String {
    let scope = safe_search_scope(ev);
    match safe_ident(&ev.topic) {
        Some(tool) => format!("scope={} tool={}", scope, tool),
        None => format!("scope={}", scope),
    }
}

fn safe_gate_rule(ev: &TelemetryEvent) -> String {
    if let Some(rk) = ev.rule.as_deref().and_then(safe_ident) {
        return rk;
    }
    if ev.detail.trim_start().to_ascii_lowercase().starts_with("berserk") {
        "berserk_lock".into()
    } else {
        "sortie_lock".into()
    }
}

fn safe_gate_deny_key(ev: &TelemetryEvent, rule: &str) -> String {
    match safe_ident(&ev.pilot) {
        Some(pilot) => format!("{} ({})", rule, pilot),
        None => rule.to_string(),
    }
}

fn safe_record_rel(detail: &str, self_rel: &str) -> Option<String> {
    let rest = detail.strip_prefix("entryplug quote verify (")?;
    let rel = rest.split_once(')')?.0.trim();
    if rel.is_empty()
        || rel.len() > 160
        || rel.contains("..")
        || rel.contains(['\\', ':'])
        || rel.chars().any(char::is_whitespace)
        || !rel.ends_with(".md")
    {
        return None;
    }
    let self_prefix = format!("{}/records/", self_rel.trim_matches('/'));
    if rel.starts_with(&self_prefix) || rel.starts_with("records/") {
        Some(rel.to_string())
    } else {
        None
    }
}

fn safe_quote_rejection(ev: &TelemetryEvent, self_rel: &str) -> String {
    let day: String = ev.ts.chars().take(10).collect();
    let reason = if ev.detail.contains("unknown corpus doc") {
        "unknown_corpus_doc"
    } else if ev.detail.contains("quote not found") {
        "quote_not_found"
    } else {
        "quote_reject"
    };
    if let Some(rel) = safe_record_rel(&ev.detail, self_rel) {
        format!("{} · {} · {}", day, rel, reason)
    } else if let Some(tool) = safe_ident(&ev.topic) {
        format!("{} · tool={} · {}", day, tool, reason)
    } else {
        format!("{} · {}", day, reason)
    }
}

/// Strip raw legacy detail before handing events to the OTLP exporter so `--otel`
/// never rehydrates private search queries, command lines, or quote text.
pub(super) fn sanitize_events_for_otel(events: &[TelemetryEvent]) -> Vec<TelemetryEvent> {
    events
        .iter()
        .map(|ev| {
            let mut clean = ev.clone();
            clean.rule = match ev.event.as_str() {
                "gate_deny" => Some(safe_gate_rule(ev)),
                "search_call" | "zero_hit" => Some(safe_search_scope(ev).to_string()),
                _ => ev.rule.as_deref().and_then(safe_ident),
            };
            clean.pilot = safe_ident(&ev.pilot).unwrap_or_default();
            clean.topic = safe_ident(&ev.topic).unwrap_or_default();
            clean.detail.clear();
            clean
        })
        .collect()
}

pub(super) fn summarize_telemetry(events: &[TelemetryEvent], self_rel: &str) -> TelemetrySummary {
    let (mut telemetry_counts, mut zero_map, mut deny_map, mut quote_rejections) = (
        HashMap::<String, usize>::new(),
        HashMap::<String, usize>::new(),
        HashMap::<String, usize>::new(),
        Vec::new(),
    );
    let (mut gate_ms, mut search_ms, mut by_rule, mut by_pilot, mut sessions) = (
        Vec::new(),
        Vec::new(),
        HashMap::<String, usize>::new(),
        HashMap::<String, usize>::new(),
        HashSet::<String>::new(),
    );

    for ev in events {
        *telemetry_counts.entry(ev.event.clone()).or_insert(0) += 1;
        if let Some(pilot) = safe_ident(&ev.pilot) {
            *by_pilot.entry(pilot).or_insert(0) += 1;
        }
        if let Some(sid) = &ev.session_id {
            sessions.insert(sid.clone());
        }
        match ev.event.as_str() {
            "zero_hit" => {
                *zero_map.entry(safe_zero_hit_key(ev)).or_insert(0) += 1;
            }
            "gate_deny" => {
                let rk = safe_gate_rule(ev);
                *deny_map.entry(safe_gate_deny_key(ev, &rk)).or_insert(0) += 1;
                if let Some(ms) = ev.latency_ms {
                    gate_ms.push(ms);
                }
                *by_rule.entry(rk).or_insert(0) += 1;
            }
            "gate_allow" => {
                if let Some(ms) = ev.latency_ms {
                    gate_ms.push(ms);
                }
            }
            "search_call" => {
                if let Some(ms) = ev.latency_ms {
                    search_ms.push(ms);
                }
            }
            "quote_reject" if quote_rejections.len() < 15 => {
                quote_rejections.push(safe_quote_rejection(ev, self_rel));
            }
            _ => {}
        }
    }

    let cnt = |k: &str| telemetry_counts.get(k).copied().unwrap_or(0);
    let (gate_denies, gate_calls, search_calls, zero_hits, quote_pass, quote_reject) = (
        cnt("gate_deny"),
        cnt("gate_deny") + cnt("gate_allow"),
        cnt("search_call"),
        cnt("zero_hit"),
        cnt("quote_pass"),
        cnt("quote_reject"),
    );
    let quote_checks = quote_pass + quote_reject;
    let observability = ObsSummary {
        gate_calls,
        gate_denies,
        gate_block_pct: pct(gate_denies, gate_calls),
        gate_p95_ms: telemetry::percentile(&gate_ms, 0.95),
        search_calls,
        zero_hits,
        zero_hit_pct: pct(zero_hits, search_calls.max(zero_hits)),
        search_p50_ms: telemetry::percentile(&search_ms, 0.50),
        search_p95_ms: telemetry::percentile(&search_ms, 0.95),
        quote_checks,
        quote_pass,
        quote_reject,
        quote_pass_pct: (quote_checks > 0).then(|| pct(quote_pass, quote_checks)),
        by_rule,
        by_pilot,
        sessions: sessions.len(),
    };

    let top_n = |m: HashMap<String, usize>, n: usize| {
        let mut v: Vec<_> = m.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        v.truncate(n);
        v
    };
    let (top_zero_hits, top_gate_denies) = (top_n(zero_map, 15), top_n(deny_map, 6));

    TelemetrySummary {
        telemetry_counts,
        observability,
        top_zero_hits,
        top_gate_denies,
        quote_rejections,
    }
}
