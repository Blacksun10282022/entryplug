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

fn pct(num: usize, den: usize) -> Option<f64> {
    (den > 0 && num <= den).then(|| (num as f64 / den as f64 * 1000.0).round() / 10.0)
}

// Legacy rows can carry full commands, queries, record paths, or private names in
// any string field. Convert only recognized categories into fixed report labels.
fn search_scope(ev: &TelemetryEvent) -> &str {
    let scope = ev
        .rule
        .as_deref()
        .or_else(|| {
            ev.detail
                .split_whitespace()
                .find_map(|tok| tok.strip_prefix("scope="))
        })
        .unwrap_or("");
    match telemetry::safe_rule(scope) {
        s @ ("tools" | "corpus" | "books" | "logs" | "memory" | "all") => s,
        _ => "unknown",
    }
}

fn gate_rule(ev: &TelemetryEvent) -> &str {
    match telemetry::safe_rule(ev.rule.as_deref().unwrap_or("")) {
        r @ ("berserk_lock" | "sortie_lock" | "sortie_except") => r,
        _ if ev.detail.trim_start().starts_with("berserk lock") => "berserk_lock",
        _ if ev.detail.trim_start().starts_with("sortie lock") => "sortie_lock",
        _ => "unknown",
    }
}

fn quote_rejection(ev: &TelemetryEvent) -> String {
    let reason = if ev.detail.contains("unknown corpus doc") {
        "unknown_corpus_doc"
    } else if ev.detail.contains("quote not found") {
        "quote_not_found"
    } else {
        "quote_reject"
    };
    match ev.ts.get(..10).and_then(crate::domain::shapes::parse_day) {
        Some(day) => format!("{day} · {reason}"),
        None => reason.into(),
    }
}

pub(super) fn summarize_telemetry(events: &[TelemetryEvent]) -> TelemetrySummary {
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
        HashSet::new(),
    );

    for ev in events {
        let event = telemetry::safe_event(&ev.event);
        *telemetry_counts.entry(event.into()).or_insert(0) += 1;
        if matches!(event, "other" | "review_done") {
            continue;
        }
        let pilot = telemetry::safe_pilot(&ev.pilot);
        if !pilot.is_empty() {
            *by_pilot.entry(pilot.into()).or_insert(0) += 1;
        }
        if let Some(sid) = ev.session_id.as_deref().filter(|s| !s.is_empty()) {
            sessions.insert(sid);
        }
        match event {
            "zero_hit" => {
                *zero_map
                    .entry(format!("scope={}", search_scope(ev)))
                    .or_insert(0) += 1;
            }
            "gate_deny" => {
                let rk = gate_rule(ev);
                let label = if pilot.is_empty() {
                    rk.into()
                } else {
                    format!("{rk} ({pilot})")
                };
                *deny_map.entry(label).or_insert(0) += 1;
                if let Some(ms) = ev.latency_ms {
                    gate_ms.push(ms);
                }
                *by_rule.entry(rk.into()).or_insert(0) += 1;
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
                quote_rejections.push(quote_rejection(ev));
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
        zero_hit_pct: pct(zero_hits, search_calls),
        search_p50_ms: telemetry::percentile(&search_ms, 0.50),
        search_p95_ms: telemetry::percentile(&search_ms, 0.95),
        quote_checks,
        quote_pass,
        quote_reject,
        quote_pass_pct: pct(quote_pass, quote_checks),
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
