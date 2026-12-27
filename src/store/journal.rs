//! The local event journal. Keep the live filename for old tools and ingest
//! legacy segments without copying, replaying, or deduplicating rows.
//! An archive contains a closed local day or a full segment of a busy day.
//! An OS lock serializes appends, rollover, collection and report snapshots.
//! Ordinary appends update the derived manifest without fsyncing on every event,
//! while completion markers, rollovers, pruning, loss/corruption recovery and
//! report snapshots publish durable checkpoints.
//! Missing, shortened or tampered files advance a high-water time, so a report
//! overlapping lost data cannot claim complete coverage.
//! Only regular, exactly named journal files are eligible for collection.
use super::{runtime, telemetry::TelemetryEvent};
use crate::{config::Config, util};
use chrono::{Duration, NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

const LIVE: &str = "telemetry.jsonl";
const LEGACY: &str = "telemetry.jsonl.1";
const STATE: &str = "telemetry-state.json";
const COMPLETED: &str = "last-review.json";
const LOCK: &str = "telemetry.lock";
const REVIEW_DONE: &str = "review_done";
const SEGMENT: u64 = 5 * 1024 * 1024;
const LIMIT: u64 = 100 * 1024 * 1024;
const RETENTION_DAYS: i64 = 30;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Serialize, Deserialize, Default, PartialEq, Eq, Debug)]
struct Manifest {
    // Relative filename -> (byte count, newest event, order-independent row checksum).
    files: BTreeMap<String, (u64, String, u64)>,
    last_review: Option<String>,
    lost_through: Option<String>,
}

#[derive(Serialize, Default, Debug)]
pub struct Coverage {
    pub complete: bool,
    pub files: usize,
    pub malformed: usize,
    pub empty: usize,
    pub requested_from: String,
    pub requested_to: String,
    pub observed_from: Option<String>,
    pub observed_to: Option<String>,
    pub lost_through: Option<String>,
}

#[derive(Default)]
pub struct Snapshot {
    pub events: Vec<TelemetryEvent>,
    pub coverage: Coverage,
    pub last_review: Option<String>,
}

enum LoadedManifest {
    Missing,
    Corrupt(Manifest),
    Valid { meta: Manifest, raw: Vec<u8> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PersistMode {
    Relaxed,
    Durable,
}

fn is_known_segment(name: &str) -> bool {
    if matches!(name, LIVE | LEGACY) {
        return true;
    }
    let Some(tail) = name
        .strip_prefix("telemetry.")
        .and_then(|s| s.strip_suffix(".jsonl"))
    else {
        return false;
    };
    let (day, seq) = tail.split_once('.').unwrap_or((tail, "0"));
    day.len() == 10
        && NaiveDate::parse_from_str(day, "%Y-%m-%d").is_ok()
        && seq.parse::<u32>().is_ok()
}

fn is_valid_ts(ts: &str) -> bool {
    ts.len() == 19 && NaiveDateTime::parse_from_str(ts, "%Y-%m-%dT%H:%M:%S").is_ok()
}

fn is_valid_event(event: &TelemetryEvent) -> bool {
    is_valid_ts(&event.ts) && !event.event.is_empty()
}

fn newer(dst: &mut Option<String>, ts: &str) {
    if !ts.is_empty() && dst.as_deref().is_none_or(|s| ts > s) {
        *dst = Some(ts.into());
    }
}

fn record_loss(lost: &mut Option<String>, last: &str) {
    if last.is_empty() {
        newer(lost, &util::now_iso());
    } else {
        newer(lost, last);
    }
}

// This checksum distinguishes a pure file split from missing history. It is
// not an event identity. Two equal rows contribute twice, even in one second.
fn row_checksum(row: &[u8]) -> u64 {
    u64::from_le_bytes(Sha256::digest(row)[..8].try_into().unwrap())
}

fn retention_cutoff() -> String {
    (util::today() - Duration::days(RETENTION_DAYS)).to_string()
}

fn serialize_event(event: &TelemetryEvent) -> io::Result<(Vec<u8>, u64)> {
    let mut line = serde_json::to_vec(event)?;
    let incoming = row_checksum(&line);
    line.push(b'\n');
    Ok((line, incoming))
}

fn next_archive_name(dir: &Path, day: &str) -> io::Result<String> {
    let mut name = format!("telemetry.{day}.jsonl");
    let mut n = 0u32;
    while dir.join(&name).try_exists()? {
        n = n
            .checked_add(1)
            .ok_or_else(|| io::Error::other("too many telemetry segments"))?;
        name = format!("telemetry.{day}.{n}.jsonl");
    }
    Ok(name)
}

fn append_live_bytes(live: &Path, bytes: u64, mut line: Vec<u8>, sync_file: bool) -> io::Result<u64> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .read(true)
        .open(live)?;
    if bytes > 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut end = [0u8; 1];
        file.read_exact(&mut end)?;
        if end[0] != b'\n' {
            line.insert(0, b'\n');
        }
    }
    file.write_all(&line)?;
    if sync_file {
        file.sync_all()?;
    }
    Ok(line.len() as u64)
}

fn load_manifest(path: &Path) -> io::Result<LoadedManifest> {
    let raw = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(LoadedManifest::Missing),
        Err(e) => return Err(e),
    };
    // A broken inventory is recoverable. Do not call the gap complete just because files still exist.
    match serde_json::from_slice::<Manifest>(&raw) {
        Ok(meta) if meta.is_well_formed() => Ok(LoadedManifest::Valid { meta, raw }),
        _ => Ok(LoadedManifest::Corrupt(Manifest {
            lost_through: Some(util::now_iso()),
            ..Manifest::default()
        })),
    }
}

fn read_last_review(path: &Path) -> Option<String> {
    fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<String>(&b).ok())
        .filter(|s| is_valid_ts(s))
}

// Caller holds `telemetry.lock`. Atomically swap the derived manifest without fsync
// so ordinary pre-tool appends avoid a disk flush on every event while remaining
// intact if a hook is interrupted mid-write.
fn publish_relaxed(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default();
    let tmp = path.with_extension(format!("{}-{}-{}.tmp", std::process::id(), nanos, seq));
    let mut out = File::create_new(&tmp)?;
    let res = out.write_all(bytes);
    drop(out);
    res.and_then(|_| fs::rename(&tmp, path)).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

fn persist_manifest(
    path: &Path,
    meta: &Manifest,
    prev_raw: Option<&[u8]>,
    mode: PersistMode,
) -> io::Result<()> {
    let encoded = serde_json::to_vec(meta).map_err(io::Error::other)?;
    if prev_raw == Some(encoded.as_slice()) {
        return Ok(());
    }
    match mode {
        PersistMode::Durable => runtime::publish(path, meta),
        PersistMode::Relaxed => publish_relaxed(path, &encoded),
    }
}

impl Manifest {
    fn is_well_formed(&self) -> bool {
        self.last_review.as_deref().is_none_or(is_valid_ts)
            && self.lost_through.as_deref().is_none_or(is_valid_ts)
            && self.files.iter().all(|(name, (_, last, _))| {
                is_known_segment(name) && (last.is_empty() || is_valid_ts(last))
            })
    }

    fn sum(&self) -> u64 {
        self.files.values().fold(0u64, |acc, f| acc.wrapping_add(f.2))
    }

    fn total_bytes(&self) -> u64 {
        self.files.values().fold(0u64, |acc, f| acc.saturating_add(f.0))
    }

    fn has_expired_archive(&self, cutoff: &str) -> bool {
        self.files
            .iter()
            .filter(|(name, _)| name.as_str() != LIVE)
            .any(|(_, (_, last, _))| !last.is_empty() && last.as_str() < cutoff)
    }

    fn try_fast_append(
        &mut self,
        dir: &Path,
        event: &TelemetryEvent,
        segment_limit: u64,
        total_limit: u64,
    ) -> io::Result<bool> {
        if event.event == REVIEW_DONE || !is_valid_event(event) {
            return Ok(false);
        }
        let date = &event.ts[..10];
        let Some((bytes, last, sum)) = self.files.get(LIVE) else {
            return Ok(false);
        };
        let (bytes, sum) = (*bytes, *sum);
        if bytes == 0 || last.get(..10) != Some(date) {
            return Ok(false);
        }
        let (line, incoming) = serialize_event(event)?;
        let max_growth = line.len() as u64 + 1;
        if bytes.saturating_add(max_growth) > segment_limit {
            return Ok(false);
        }
        let cutoff = retention_cutoff();
        if self.total_bytes().saturating_add(max_growth) > total_limit
            || self.has_expired_archive(&cutoff)
        {
            return Ok(false);
        }
        let live = dir.join(LIVE);
        let meta = match fs::symlink_metadata(&live) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        if !meta.file_type().is_file() {
            return Err(io::Error::other("invalid telemetry file type"));
        }
        if meta.len() != bytes {
            return Ok(false);
        }
        // An external rollover can replace LIVE with exactly as many bytes. Its new
        // archive must be reconciled before we carry the old checksum into another append.
        for entry in fs::read_dir(dir)? {
            let name = entry?.file_name();
            let name = name.to_string_lossy();
            if is_known_segment(&name) && !self.files.contains_key(name.as_ref()) { return Ok(false); }
        }
        let written = append_live_bytes(&live, bytes, line, false)?;
        let newest = if event.ts.as_str() > last.as_str() {
            event.ts.clone()
        } else {
            last.clone()
        };
        self.files.insert(
            LIVE.into(),
            (bytes + written, newest, sum.wrapping_add(incoming)),
        );
        Ok(true)
    }

    fn read_segment(
        &mut self,
        path: &Path,
        since: Option<&str>,
        out: &mut Snapshot,
    ) -> io::Result<(String, u64)> {
        out.coverage.files += 1;
        let mut last = String::new();
        let mut sum = 0u64;
        for row in BufReader::new(File::open(path)?).split(b'\n') {
            let bytes = row?;
            let trimmed = bytes.strip_suffix(b"\r").unwrap_or(&bytes);
            sum = sum.wrapping_add(row_checksum(trimmed));
            let Ok(ev) = serde_json::from_slice::<TelemetryEvent>(&bytes) else {
                out.coverage.malformed += 1;
                continue;
            };
            if !is_valid_event(&ev) {
                out.coverage.malformed += 1;
                continue;
            }
            if ev.event == REVIEW_DONE {
                newer(&mut self.last_review, &ev.ts);
            }
            if ev.ts > last {
                last.clone_from(&ev.ts);
            }
            if out
                .coverage
                .observed_from
                .as_deref()
                .is_none_or(|s| ev.ts.as_str() < s)
            {
                out.coverage.observed_from = Some(ev.ts.clone());
            }
            newer(&mut out.coverage.observed_to, &ev.ts);
            if since.is_some_and(|start| ev.ts.as_str() >= start) {
                out.events.push(ev);
            }
        }
        if last.is_empty() {
            out.coverage.empty += 1;
        }
        Ok((last, sum))
    }

    fn scan(&mut self, dir: &Path, since: Option<&str>, out: &mut Snapshot) -> io::Result<()> {
        let before = self.sum();
        let mut lost = None;
        let mut old = std::mem::take(&mut self.files);
        let mut possible_rotation=None;
        let mut added=Vec::new();
        for item in fs::read_dir(dir)? {
            let item = item?;
            let name = item.file_name().to_string_lossy().into_owned();
            if !is_known_segment(&name) {
                continue;
            }
            if !item.file_type()?.is_file() {
                return Err(io::Error::other("invalid telemetry file type"));
            }
            let size = item.metadata()?.len();
            if let Some((old_bytes, old_last, old_sum)) = old.remove(&name) {
                if since.is_none() && size == old_bytes && name != LIVE {
                    self.files.insert(name, (size, old_last, old_sum));
                    continue;
                }
                let (last, sum) = self.read_segment(&item.path(), since, out)?;
                if old_bytes > size || (old_bytes == size && sum != old_sum) {
                    if name == LIVE { possible_rotation = Some((old_bytes, old_sum, old_last)); }
                    else { record_loss(&mut lost, &old_last); }
                }
                self.files.insert(name, (size, last, sum));
            } else {
                let (last, sum) = self.read_segment(&item.path(), since, out)?;
                if name!=LIVE {added.push((size,sum));}
                self.files.insert(name, (size, last, sum));
            }
        }
        if let Some((size, sum, ts)) = possible_rotation {
            if !added.contains(&(size, sum)) { record_loss(&mut lost, &ts); }
        }
        if self.sum() != before {
            for (old_bytes, old_last, _) in old.values() {
                if *old_bytes > 0 {
                    record_loss(&mut lost, old_last);
                }
            }
            if let Some(ts) = lost {
                newer(&mut self.lost_through, &ts);
            }
        }
        if let Some(start) = since {
            let cov = &mut out.coverage;
            cov.requested_from = start.into();
            cov.lost_through = self.lost_through.clone();
            cov.complete = cov.malformed == 0
                && cov.empty == 0
                && cov.observed_from.as_deref().is_some_and(|t| t <= start)
                && cov.lost_through.as_deref().is_none_or(|t| t < start);
            out.events.sort_by(|a, b| a.ts.cmp(&b.ts));
        }
        Ok(())
    }

    fn append_event(
        &mut self,
        dir: &Path,
        event: &TelemetryEvent,
        segment_limit: u64,
        total_limit: u64,
    ) -> io::Result<bool> {
        let (line, incoming) = serialize_event(event)?;
        let live = dir.join(LIVE);
        let (mut bytes, mut last, mut sum) = self.files.remove(LIVE).unwrap_or_default();
        let fallback_day = util::today_iso();
        let date = if is_valid_ts(&event.ts) {
            &event.ts[..10]
        } else {
            fallback_day.as_str()
        };
        let mut rotated = false;
        let day_changed = !last.is_empty() && last.get(..10) != Some(date);
        if bytes > 0 && (day_changed || bytes.saturating_add(line.len() as u64) > segment_limit) {
            let day = last.get(..10).filter(|d| d.len() == 10).unwrap_or(date);
            let archive = next_archive_name(dir, day)?;
            fs::rename(&live, dir.join(&archive))?;
            self.files.insert(archive, (bytes, last, sum));
            runtime::publish(&dir.join(STATE),self)?;
            bytes = 0;
            last = String::new();
            sum = 0;
            rotated = true;
        }
        let is_review = event.event == REVIEW_DONE && is_valid_ts(&event.ts);
        let written = append_live_bytes(&live, bytes, line, is_review)?;
        if is_review {
            newer(&mut self.last_review, &event.ts);
        }
        if is_valid_event(event) && event.ts > last {
            last.clone_from(&event.ts);
        }
        self.files.insert(
            LIVE.into(),
            (bytes + written, last, sum.wrapping_add(incoming)),
        );
        let pruned = self.collect(dir, total_limit)?;
        Ok(rotated || pruned || is_review)
    }

    fn collect(&mut self, dir: &Path, limit: u64) -> io::Result<bool> {
        let cutoff = retention_cutoff();
        let mut total = self.total_bytes();
        let mut archives: Vec<_> = self
            .files
            .iter()
            .filter(|(name, _)| name.as_str() != LIVE)
            .map(|(name, (bytes, last, _))| (last.clone(), name.clone(), *bytes))
            .collect();
        archives.sort();
        let mut pruned = false;
        for (last, name, size) in archives {
            if total <= limit && (last.is_empty() || last.as_str() >= cutoff.as_str()) {
                continue;
            }
            fs::remove_file(dir.join(&name))?;
            self.files.remove(&name);
            if size > 0 {
                record_loss(&mut self.lost_through, &last);
            }
            total = total.saturating_sub(size);
            pruned = true;
        }
        Ok(pruned)
    }
}

fn append_in_dir(
    dir: &Path,
    event: &TelemetryEvent,
    segment_limit: u64,
    total_limit: u64,
) -> io::Result<PersistMode> {
    let _guard = runtime::state_lock(dir, LOCK)?;
    let state = dir.join(STATE);
    let (mut meta, prev_raw, mut durable) = match load_manifest(&state)? {
        LoadedManifest::Valid { mut meta, raw } => {
            if meta.try_fast_append(dir, event, segment_limit, total_limit)? {
                persist_manifest(&state, &meta, Some(&raw), PersistMode::Relaxed)?;
                return Ok(PersistMode::Relaxed);
            }
            (meta, Some(raw), false)
        }
        LoadedManifest::Missing => (Manifest::default(), None, true),
        LoadedManifest::Corrupt(meta) => (meta, None, true),
    };

    let completed = dir.join(COMPLETED);
    let mut saved = read_last_review(&completed);
    if let Some(ts) = &saved {
        newer(&mut meta.last_review, ts);
    }
    let lost_before = meta.lost_through.clone();
    let mut out = Snapshot::default();
    meta.scan(dir, None, &mut out)?;
    // Import the last historical completion before a first write can age its segment out.
    if meta.last_review != saved {
        runtime::publish(&completed, &meta.last_review)?;
        saved = meta.last_review.clone();
        durable = true;
    }
    let structural = meta.append_event(dir, event, segment_limit, total_limit)?;
    if meta.last_review != saved {
        runtime::publish(&completed, &meta.last_review)?;
        durable = true;
    }
    if structural || meta.lost_through != lost_before {
        durable = true;
    }
    let mode = if durable {
        PersistMode::Durable
    } else {
        PersistMode::Relaxed
    };
    persist_manifest(&state, &meta, prev_raw.as_deref(), mode)?;
    Ok(mode)
}

fn read_in_dir(dir: &Path, since: Option<&str>) -> io::Result<Snapshot> {
    let _guard = runtime::state_lock(dir, LOCK)?;
    let state = dir.join(STATE);
    let (mut meta, prev_raw, mut durable) = match load_manifest(&state)? {
        LoadedManifest::Valid { meta, raw } => (meta, Some(raw), false),
        LoadedManifest::Missing => (Manifest::default(), None, true),
        LoadedManifest::Corrupt(meta) => (meta, None, true),
    };
    let completed = dir.join(COMPLETED);
    let saved = read_last_review(&completed);
    if let Some(ts) = &saved {
        newer(&mut meta.last_review, ts);
    }
    let lost_before = meta.lost_through.clone();
    let mut out = Snapshot::default();
    meta.scan(dir, since, &mut out)?;
    if meta.last_review != saved {
        runtime::publish(&completed, &meta.last_review)?;
        durable = true;
    }
    out.coverage.requested_to = util::now_iso();
    if meta.lost_through != lost_before || since.is_some() {
        durable = true;
    }
    let mode = if durable {
        PersistMode::Durable
    } else {
        PersistMode::Relaxed
    };
    persist_manifest(&state, &meta, prev_raw.as_deref(), mode)?;
    out.last_review = meta.last_review;
    Ok(out)
}

pub fn snapshot(cfg: &Config, since: &str) -> io::Result<Snapshot> {
    read_in_dir(&cfg.kb_dir(), Some(since))
}

pub fn append(cfg: &Config, event: &TelemetryEvent) -> io::Result<()> {
    append_in_dir(&cfg.kb_dir(), event, SEGMENT, LIMIT).map(drop)
}

pub fn last_review_ts(cfg: &Config) -> io::Result<Option<String>> {
    Ok(read_in_dir(&cfg.kb_dir(), None)?.last_review)
}

pub fn mark_reviewed(cfg: &Config, _since: &str, topic: Option<&str>) -> io::Result<String> {
    let ts = util::now_iso();
    // Topic-scoped reviews reset their topic pulse in the caller; they must not
    // advance global `last_review` or write the raw topic string into the journal.
    if topic.is_some_and(|t| !t.trim().is_empty()) {
        return Ok(ts);
    }
    let done = TelemetryEvent {
        ts,
        event: REVIEW_DONE.into(),
        detail: String::new(),
        topic: String::new(),
        pilot: String::new(),
        session_id: None,
        rule: None,
        latency_ms: None,
        hits: None,
    };
    append(cfg, &done)?;
    Ok(done.ts)
}

impl Coverage {
    pub fn summary(&self) -> String {
        let verdict = if self.complete {
            "complete"
        } else {
            "INCOMPLETE (observed counts only)"
        };
        format!(
            "Coverage: {verdict}, requested {} to {}, retained {} to {}, {} files, {} malformed, {} empty, missing through {}",
            self.requested_from,
            self.requested_to,
            self.observed_from.as_deref().unwrap_or("unknown"),
            self.observed_to.as_deref().unwrap_or("unknown"),
            self.files,
            self.malformed,
            self.empty,
            self.lost_through.as_deref().unwrap_or("none known")
        )
    }
}

#[cfg(test)]
#[path = "../../tests/unit/journal.rs"]
mod tests;
