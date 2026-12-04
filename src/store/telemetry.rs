use crate::{config::Config, store, util};
use chrono::{Local, NaiveDateTime, TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashMap, fs::OpenOptions, io::Write, path::PathBuf};

const MAX_TELEMETRY_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlindEntry { pub ts: String, pub file: String, pub sha1: String, pub verdict_hash: String, pub has_chosen: bool }
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetryEvent {
    pub ts: String, pub event: String,
    #[serde(default)] pub detail: String, #[serde(default)] pub pilot: String, #[serde(default)] pub topic: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub rule: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub latency_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub hits: Option<usize>,
}
#[derive(Debug, Clone, Serialize)]
pub struct TopicPulseRow { pub topic: String, pub sessions_since: i64, pub fragments_since: i64, pub last_seen: String, pub last_reviewed: String }

pub fn blind_path(cfg: &Config) -> PathBuf { cfg.kb_dir().join("blind.jsonl") }
pub fn telemetry_path(cfg: &Config) -> PathBuf { cfg.kb_dir().join("telemetry.jsonl") }

pub fn read_blind_map(cfg: &Config) -> HashMap<String, BlindEntry> {
    let mut map = HashMap::new();
    for line in std::fs::read_to_string(blind_path(cfg)).unwrap_or_default().lines() { if let Ok(e) = serde_json::from_str::<BlindEntry>(line) { map.entry(e.file.clone()).or_insert(e); } }
    map
}

pub fn record_blind_commitment(cfg: &Config, rel: &str, text: &str, verdict: &str, has_chosen: bool) {
    if verdict.trim().is_empty() || read_blind_map(cfg).contains_key(rel) { return; }
    let entry = BlindEntry { ts: util::now_iso(), file: rel.into(), sha1: util::sha1_hex(text.as_bytes()), verdict_hash: util::sha256_hex(verdict.trim().as_bytes())[..16].into(), has_chosen };
    let p = blind_path(cfg);
    if let Some(par) = p.parent() { let _ = std::fs::create_dir_all(par); }
    if let (Ok(line), Ok(mut fh)) = (serde_json::to_string(&entry), OpenOptions::new().create(true).append(true).open(&p)) { let _ = writeln!(fh, "{}", line); }
}

pub fn log_event(cfg: &Config, event: &str, detail: &str, pilot: &str, topic: &str) { log_span(cfg, event, detail, pilot, topic, None, None, None, None); }

pub fn log_span(cfg: &Config, event: &str, detail: &str, pilot: &str, topic: &str, session_id: Option<&str>, rule: Option<&str>, latency_ms: Option<f64>, hits: Option<usize>) {
    // `plug check --contact` probes the gates on purpose; counting them as denials buried the real ones (44 of 48 on 2026-11-25).
    if std::env::var("PLUG_PROBE").ok().as_deref() == Some("1") { return; }
    let p = telemetry_path(cfg);
    if let Some(par) = p.parent() { let _ = std::fs::create_dir_all(par); }
    if std::fs::metadata(&p).map(|m| m.len() >= MAX_TELEMETRY_BYTES).unwrap_or(false) { let _ = std::fs::rename(&p, cfg.kb_dir().join("telemetry.jsonl.1")); }
    let ev = TelemetryEvent { ts: util::now_iso(), event: event.into(), detail: detail.chars().take(240).collect(), pilot: pilot.into(), topic: topic.into(), session_id: session_id.filter(|s| !s.is_empty()).map(String::from), rule: rule.filter(|s| !s.is_empty()).map(String::from), latency_ms: latency_ms.map(|v| (v * 100.0).round() / 100.0), hits };
    if let (Ok(line), Ok(mut fh)) = (serde_json::to_string(&ev), OpenOptions::new().create(true).append(true).open(&p)) { let _ = writeln!(fh, "{}", line); }
}

pub fn read_events(cfg: &Config, since_iso: &str) -> Vec<TelemetryEvent> {
    std::fs::read_to_string(telemetry_path(cfg)).ok().into_iter().flat_map(|r| r.lines().filter_map(|l| serde_json::from_str::<TelemetryEvent>(l).ok()).collect::<Vec<_>>()).filter(|e| e.ts.as_str() >= since_iso).collect()
}

pub fn percentile(vals: &[f64], p: f64) -> Option<f64> {
    if vals.is_empty() { return None; }
    let mut s = vals.to_vec(); s.sort_by(|a, b| a.total_cmp(b));
    let idx = (((s.len() as f64) * p).ceil() as usize).saturating_sub(1).min(s.len() - 1);
    Some((s[idx] * 100.0).round() / 100.0)
}

pub fn export_otel_json(events: &[TelemetryEvent]) -> Value {
    let spans: Vec<Value> = events.iter().enumerate().map(|(i, e)| {
        let start_ns = NaiveDateTime::parse_from_str(&e.ts, "%Y-%m-%dT%H:%M:%S").ok().and_then(|dt| Local.from_local_datetime(&dt).earliest()).and_then(|dt| dt.timestamp_nanos_opt()).unwrap_or(0).max(0) as u64;
        let end_ns = start_ns + (e.latency_ms.unwrap_or(0.0).max(0.0) * 1_000_000.0) as u64;
        let trace_id = util::sha256_hex(e.session_id.as_deref().unwrap_or_else(|| &e.ts[..10.min(e.ts.len())]).as_bytes())[..32].to_string();
        let span_id = util::sha256_hex(format!("{}:{}:{}", e.ts, e.event, i).as_bytes())[..16].to_string();
        let mut attrs: Vec<Value> = [("entryplug.pilot", e.pilot.as_str()), ("entryplug.topic", e.topic.as_str()), ("entryplug.detail", e.detail.as_str()), ("entryplug.session_id", e.session_id.as_deref().unwrap_or("")), ("entryplug.rule", e.rule.as_deref().unwrap_or(""))].into_iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| json!({"key": k, "value": {"stringValue": v}})).collect();
        if let Some(h) = e.hits { attrs.push(json!({"key": "entryplug.hits", "value": {"intValue": h.to_string()}})); }
        let code = if matches!(e.event.as_str(), "gate_deny" | "quote_reject") { 2 } else { 1 };
        json!({"traceId": trace_id, "spanId": span_id, "name": format!("entryplug.{}", e.event), "kind": 1, "startTimeUnixNano": start_ns.to_string(), "endTimeUnixNano": end_ns.to_string(), "attributes": attrs, "status": {"code": code}})
    }).collect();
    json!({"resourceSpans": [{"resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "entryplug"}}, {"key": "service.version", "value": {"stringValue": util::VERSION}}]}, "scopeSpans": [{"scope": {"name": "entryplug.telemetry", "version": util::VERSION}, "spans": spans}]}]})
}

pub fn last_review_ts(cfg: &Config) -> Option<String> { std::fs::read_to_string(telemetry_path(cfg)).ok()?.lines().filter_map(|l| serde_json::from_str::<TelemetryEvent>(l).ok()).filter(|e| e.event == "review_done").map(|e| e.ts).last() }

pub fn bump_topic_pulse(cfg: &Config, topic: &str, add_session: i64, add_fragment: i64) {
    let t = topic.trim(); if t.is_empty() { return; }
    let Ok(con) = store::open_rw(&cfg.index_path()) else { return }; if !store::is_v2_schema(&con) { return; }
    let _ = con.execute("INSERT INTO topic_pulse(topic, sessions_since, fragments_since, last_seen, last_reviewed) VALUES(?1,?2,?3,?4,'') ON CONFLICT(topic) DO UPDATE SET sessions_since=sessions_since+excluded.sessions_since, fragments_since=fragments_since+excluded.fragments_since, last_seen=excluded.last_seen", rusqlite::params![t, add_session, add_fragment, util::now_iso()]);
}

pub fn reset_topic_pulse(cfg: &Config, topic: Option<&str>) {
    let Ok(con) = store::open_rw(&cfg.index_path()) else { return }; if !store::is_v2_schema(&con) { return; }
    let now = util::now_iso();
    if let Some(t) = topic { let _ = con.execute("UPDATE topic_pulse SET sessions_since=0, fragments_since=0, last_reviewed=?1 WHERE lower(topic)=lower(?2)", rusqlite::params![now, t]); }
    else { let _ = con.execute("UPDATE topic_pulse SET sessions_since=0, fragments_since=0, last_reviewed=?1", [&now]); }
}

pub fn list_topic_pulse(cfg: &Config) -> Vec<TopicPulseRow> {
    let Ok(con) = store::open_ro(&cfg.index_path()) else { return Vec::new() };
    let Ok(mut st) = con.prepare("SELECT topic, sessions_since, fragments_since, last_seen, last_reviewed FROM topic_pulse ORDER BY (sessions_since + fragments_since) DESC, last_seen DESC") else { return Vec::new() };
    st.query_map([], |r| Ok(TopicPulseRow { topic: r.get(0)?, sessions_since: r.get(1)?, fragments_since: r.get(2)?, last_seen: r.get(3)?, last_reviewed: r.get(4)? })).ok().into_iter().flatten().filter_map(Result::ok).collect()
}
