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

pub fn mark_reviewed(cfg: &Config, _since: &str, _topic: Option<&str>) -> io::Result<String> {
    let done = TelemetryEvent {
        ts: util::now_iso(),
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
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::thread;

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct Fixture(PathBuf);

    impl Fixture {
        fn new(tag: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "ep3-journal-{tag}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join(".kb")).unwrap();
            Self(dir)
        }

        fn cfg(&self) -> Config {
            {let mut cfg=Config::default();cfg.root=self.0.clone();cfg.index_rel=".kb/state.sqlite".into();cfg}
        }

        fn kb(&self) -> PathBuf {
            self.0.join(".kb")
        }

        fn write_rows(&self, name: &str, rows: &[TelemetryEvent]) {
            let mut buf = Vec::new();
            for row in rows {
                buf.extend_from_slice(&serde_json::to_vec(row).unwrap());
                buf.push(b'\n');
            }
            fs::write(self.kb().join(name), buf).unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn day_ts(days_ago: i64, hms: &str) -> String {
        format!("{}T{hms}", util::today() - Duration::days(days_ago))
    }

    fn make_event(ts: &str, event: &str, detail: &str) -> TelemetryEvent {
        TelemetryEvent {
            ts: ts.into(),
            event: event.into(),
            detail: detail.into(),
            pilot: String::new(),
            topic: String::new(),
            session_id: None,
            rule: None,
            latency_ms: None,
            hits: None,
        }
    }

    #[test]
    fn ordinary_appends_use_relaxed_fast_path_and_durable_review_checkpoints() {
        let fix = Fixture::new("fast-path");
        let kb = fix.kb();
        let cfg = fix.cfg();

        let e0 = make_event(&day_ts(0, "00:00:00"), "gate_allow", "first");
        let e1 = make_event(&day_ts(0, "00:01:00"), "gate_allow", "second");
        let e2 = make_event(&day_ts(0, "00:02:00"), "gate_allow", "third");
        let rev = make_event(&day_ts(0, "00:03:00"), REVIEW_DONE, "since=7d topic=all");
        let e3 = make_event(&day_ts(0, "00:04:00"), "gate_allow", "fourth");

        assert_eq!(append_in_dir(&kb, &e0, SEGMENT, LIMIT).unwrap(), PersistMode::Durable);
        assert_eq!(append_in_dir(&kb, &e1, SEGMENT, LIMIT).unwrap(), PersistMode::Relaxed);
        assert_eq!(append_in_dir(&kb, &e2, SEGMENT, LIMIT).unwrap(), PersistMode::Relaxed);
        assert_eq!(append_in_dir(&kb, &rev, SEGMENT, LIMIT).unwrap(), PersistMode::Durable);
        assert_eq!(append_in_dir(&kb, &e3, SEGMENT, LIMIT).unwrap(), PersistMode::Relaxed);

        let snap = snapshot(&cfg, &day_ts(0, "00:00:00")).unwrap();
        assert!(snap.coverage.complete);
        assert!(snap.coverage.summary().starts_with("Coverage: complete,"));
        assert_eq!(snap.coverage.malformed, 0);
        assert_eq!(snap.coverage.empty, 0);
        assert_eq!(snap.events.len(), 5);
        assert_eq!(snap.last_review.as_deref(), Some(rev.ts.as_str()));
        assert_eq!(read_last_review(&kb.join(COMPLETED)).as_deref(), Some(rev.ts.as_str()));
        assert!(!fs::read_dir(&kb)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().ends_with(".tmp")));

        // Public mark_reviewed persists completion durably beyond yesterday's review.
        let fix_mark = Fixture::new("mark-reviewed");
        let cfg_mark = fix_mark.cfg();
        let prev = make_event(&day_ts(1, "00:00:00"), REVIEW_DONE, "prior");
        append(&cfg_mark, &prev).unwrap();
        let marked = mark_reviewed(&cfg_mark, "7d", Some("ops")).unwrap();
        assert!(marked > prev.ts);
        assert_eq!(last_review_ts(&cfg_mark).unwrap().as_deref(), Some(marked.as_str()));
        assert_eq!(
            read_last_review(&fix_mark.kb().join(COMPLETED)).as_deref(),
            Some(marked.as_str())
        );
    }

    #[test]
    fn tail_repair_isolates_partial_lines_on_full_and_fast_paths() {
        // External partial bytes after a valid row trigger full-path tail repair.
        let fix = Fixture::new("tail-full");
        let cfg = fix.cfg();
        let e1 = make_event(&day_ts(0, "00:00:00"), "gate_allow", "ok1");
        let e2 = make_event(&day_ts(0, "00:01:00"), "gate_allow", "ok2");
        append(&cfg, &e1).unwrap();
        OpenOptions::new()
            .append(true)
            .open(fix.kb().join(LIVE))
            .unwrap()
            .write_all(b"{partial")
            .unwrap();
        append(&cfg, &e2).unwrap();

        let content = fs::read_to_string(fix.kb().join(LIVE)).unwrap();
        assert!(content.contains("{partial\n"));
        let snap = snapshot(&cfg, &day_ts(0, "00:00:00")).unwrap();
        assert_eq!(snap.events.len(), 2);
        assert_eq!(snap.coverage.malformed, 1);
        assert_eq!(snap.coverage.empty, 0);
        assert!(!snap.coverage.complete);
        assert!(snap.coverage.lost_through.is_none());

        // Fast-path tail repair when manifest already matches a trailing CR without LF.
        let fix_fast = Fixture::new("tail-fast");
        let cfg_fast = fix_fast.cfg();
        let mut raw = serde_json::to_vec(&e1).unwrap();
        raw.extend_from_slice(b"\n{broken\r");
        fs::write(fix_fast.kb().join(LIVE), raw).unwrap();
        let pre = snapshot(&cfg_fast, &day_ts(0, "00:00:00")).unwrap();
        assert_eq!(pre.events.len(), 1);
        assert_eq!(pre.coverage.malformed, 1);

        let mode = append_in_dir(&fix_fast.kb(), &e2, SEGMENT, LIMIT).unwrap();
        assert_eq!(mode, PersistMode::Relaxed);
        let post = snapshot(&cfg_fast, &day_ts(0, "00:00:00")).unwrap();
        assert_eq!(post.events.len(), 2);
        assert_eq!(post.coverage.malformed, 1);
        assert!(post.coverage.lost_through.is_none());

        // Live file holding only a partial line is repaired in place without spawning an archive.
        let fix_only = Fixture::new("tail-only-partial");
        let cfg_only = fix_only.cfg();
        fs::write(fix_only.kb().join(LIVE), b"{truncated").unwrap();
        append(&cfg_only, &e1).unwrap();
        let only = snapshot(&cfg_only, &day_ts(0, "00:00:00")).unwrap();
        assert_eq!(only.events.len(), 1);
        assert_eq!(only.coverage.files, 1);
        assert_eq!(only.coverage.malformed, 1);
        assert_eq!(only.coverage.empty, 0);
        assert!(!only.coverage.complete);
    }

    #[test]
    fn loss_detection_catches_truncation_deletion_and_same_size_tampering() {
        // Truncating live events after relaxed appends must be reported as loss.
        let fix = Fixture::new("loss-trunc");
        let kb = fix.kb();
        let cfg = fix.cfg();
        let old = make_event(&day_ts(2, "00:00:00"), "search_call", "seed");
        let e1 = make_event(&day_ts(0, "00:00:00"), "gate_allow", "one");
        let e2 = make_event(&day_ts(0, "00:01:00"), "gate_allow", "two");
        let e3 = make_event(&day_ts(0, "00:02:00"), "gate_allow", "three");

        append_in_dir(&kb, &old, SEGMENT, LIMIT).unwrap();
        append_in_dir(&kb, &e1, SEGMENT, LIMIT).unwrap();
        assert_eq!(append_in_dir(&kb, &e2, SEGMENT, LIMIT).unwrap(), PersistMode::Relaxed);
        assert_eq!(append_in_dir(&kb, &e3, SEGMENT, LIMIT).unwrap(), PersistMode::Relaxed);

        fix.write_rows(LIVE, &[e1.clone()]);
        let snap = snapshot(&cfg, &day_ts(1, "00:00:00")).unwrap();
        assert!(!snap.coverage.complete);
        assert_eq!(snap.coverage.lost_through.as_deref(), Some(e3.ts.as_str()));

        // Deleting live file after relaxed appends must also be detected.
        let fix_del = Fixture::new("loss-del");
        let kb_del = fix_del.kb();
        let cfg_del = fix_del.cfg();
        append_in_dir(&kb_del, &old, SEGMENT, LIMIT).unwrap();
        append_in_dir(&kb_del, &e1, SEGMENT, LIMIT).unwrap();
        assert_eq!(append_in_dir(&kb_del, &e2, SEGMENT, LIMIT).unwrap(), PersistMode::Relaxed);
        fs::remove_file(kb_del.join(LIVE)).unwrap();

        let snap_del = snapshot(&cfg_del, &day_ts(1, "00:00:00")).unwrap();
        assert!(!snap_del.coverage.complete);
        assert_eq!(snap_del.coverage.lost_through.as_deref(), Some(e2.ts.as_str()));

        // Same-size in-place content replacement must be caught via checksum mismatch.
        let fix_tamper = Fixture::new("loss-tamper");
        let kb_tamper = fix_tamper.kb();
        let cfg_tamper = fix_tamper.cfg();
        let a = make_event(&day_ts(0, "00:00:00"), "gate_allow", "aaaa");
        let b = make_event(&day_ts(0, "00:01:00"), "gate_allow", "cccc");
        append_in_dir(&kb_tamper, &old, SEGMENT, LIMIT).unwrap();
        append_in_dir(&kb_tamper, &a, SEGMENT, LIMIT).unwrap();
        assert_eq!(append_in_dir(&kb_tamper, &b, SEGMENT, LIMIT).unwrap(), PersistMode::Relaxed);

        let orig = fs::read_to_string(kb_tamper.join(LIVE)).unwrap();
        let replaced = orig.replacen("cccc", "dddd", 1);
        assert_eq!(orig.len(), replaced.len());
        fs::write(kb_tamper.join(LIVE), replaced).unwrap();

        let snap_tamper = snapshot(&cfg_tamper, &day_ts(1, "00:00:00")).unwrap();
        assert!(!snap_tamper.coverage.complete);
        assert_eq!(snap_tamper.coverage.lost_through.as_deref(), Some(b.ts.as_str()));
    }

    #[test]
    fn clean_resegmentation_across_legacy_and_daily_segments_stays_complete() {
        let fix = Fixture::new("resegment");
        let cfg = fix.cfg();
        let rows = [
            make_event(&day_ts(3, "00:00:00"), "search_call", "d3"),
            make_event(&day_ts(2, "00:00:00"), "zero_hit", "d2"),
            make_event(&day_ts(1, "00:00:00"), "gate_allow", "d1a"),
            make_event(&day_ts(1, "00:00:00"), "gate_allow", "d1b"),
        ];
        fix.write_rows(LIVE, &rows);
        let initial = snapshot(&cfg, &day_ts(2, "00:00:00")).unwrap();
        assert!(initial.coverage.complete);
        assert_eq!(initial.events.len(), 3);

        let daily = format!("telemetry.{}.jsonl", &rows[1].ts[..10]);
        fix.write_rows(LEGACY, &rows[..1]);
        fix.write_rows(&daily, &rows[1..2]);
        fix.write_rows(LIVE, &rows[2..]);

        let split = snapshot(&cfg, &day_ts(2, "00:00:00")).unwrap();
        assert!(split.coverage.complete);
        assert!(split.coverage.lost_through.is_none());
        assert_eq!(split.coverage.files, 3);
        assert_eq!(split.events.len(), 3);
    }

    #[test]
    fn malformed_rows_corrupt_manifest_empty_files_and_bad_types_are_handled() {
        let fix = Fixture::new("malformed");
        let kb = fix.kb();
        let cfg = fix.cfg();
        let review_ev = make_event(&day_ts(5, "00:00:00"), REVIEW_DONE, "legacy");
        let good_ev = make_event(&day_ts(1, "00:00:00"), "gate_allow", "good");
        fix.write_rows(LEGACY, &[review_ev.clone()]);

        let mut mixed = serde_json::to_vec(&good_ev).unwrap();
        mixed.extend_from_slice(b"\nnot json\n");
        mixed.extend_from_slice(b"{\"ts\":\"bad\",\"event\":\"gate_allow\"}\n");
        mixed.extend_from_slice(
            format!("{{\"ts\":\"{}\",\"event\":\"\"}}\n", day_ts(1, "00:01:00")).as_bytes(),
        );
        mixed.extend_from_slice(b"\xff\xfe invalid utf8\n\n");
        fs::write(kb.join(LIVE), mixed).unwrap();

        let snap = snapshot(&cfg, &day_ts(2, "00:00:00")).unwrap();
        assert_eq!(snap.events.len(), 1);
        assert_eq!(snap.coverage.malformed, 5);
        assert!(!snap.coverage.complete);
        assert_eq!(snap.last_review.as_deref(), Some(review_ev.ts.as_str()));
        assert!(kb.join(COMPLETED).is_file());

        // Corrupt manifest recovers conservatively while preserving last-review.json.
        fs::write(kb.join(STATE), b"{truncated").unwrap();
        let recovered = snapshot(&cfg, &day_ts(2, "00:00:00")).unwrap();
        assert!(!recovered.coverage.complete);
        assert!(recovered.coverage.summary().starts_with("Coverage: INCOMPLETE"));
        assert!(recovered.coverage.lost_through.is_some());
        assert_eq!(recovered.last_review.as_deref(), Some(review_ev.ts.as_str()));

        // Syntactically valid manifest with invalid segment key is also treated as corrupt.
        let bad_manifest = format!(
            "{{\"files\":{{\"../bad\":[1,\"{}\",0]}},\"last_review\":null,\"lost_through\":null}}",
            day_ts(1, "00:00:00")
        );
        fs::write(kb.join(STATE), bad_manifest).unwrap();
        let bad_rec = snapshot(&cfg, &day_ts(2, "00:00:00")).unwrap();
        assert!(!bad_rec.coverage.complete);
        assert!(bad_rec.coverage.lost_through.is_some());
        assert_eq!(bad_rec.last_review.as_deref(), Some(review_ev.ts.as_str()));

        // Deleting legacy segment and corrupting last-review.json still recovers from manifest.
        fs::remove_file(kb.join(LEGACY)).unwrap();
        fs::write(kb.join(COMPLETED), b"\"not-a-timestamp\"").unwrap();
        let ts = last_review_ts(&cfg).unwrap();
        assert_eq!(ts.as_deref(), Some(review_ev.ts.as_str()));
        assert_eq!(read_last_review(&kb.join(COMPLETED)).as_deref(), Some(review_ev.ts.as_str()));

        // Empty 0-byte segment marks coverage incomplete.
        let fix_empty = Fixture::new("empty-file");
        fs::write(fix_empty.kb().join(LIVE), b"").unwrap();
        let empty = snapshot(&fix_empty.cfg(), &day_ts(0, "00:00:00")).unwrap();
        assert_eq!(empty.coverage.empty, 1);
        assert!(!empty.coverage.complete);

        // Non-regular file at a known journal path is rejected.
        let fix_dir = Fixture::new("bad-type");
        fs::create_dir(fix_dir.kb().join(LIVE)).unwrap();
        assert!(append(&fix_dir.cfg(), &good_ev).is_err());
        assert!(snapshot(&fix_dir.cfg(), &day_ts(1, "00:00:00")).is_err());
    }

    #[test]
    fn segment_naming_size_rollover_and_retention_pruning_work() {
        assert!(is_known_segment("telemetry.jsonl"));
        assert!(is_known_segment("telemetry.jsonl.1"));
        assert!(is_known_segment("telemetry.2026-12-25.jsonl"));
        assert!(is_known_segment("telemetry.2026-12-25.1.jsonl"));
        assert!(!is_known_segment("telemetry.other.jsonl"));
        assert!(!is_known_segment("telemetry-state.json"));
        assert!(!is_known_segment("telemetry.2026-1-5.jsonl"));
        assert!(!is_known_segment("telemetry.2026-12-25.x.jsonl"));

        // Size-based rollover and global byte-limit collection.
        let fix = Fixture::new("rollover");
        let kb = fix.kb();
        let cfg = fix.cfg();
        let sample = make_event(&day_ts(0, "00:00:00"), "gate_allow", "payload-0123456789");
        let line_len = serialize_event(&sample).unwrap().0.len() as u64;
        let seg_limit = line_len * 2 + 4;

        let ev = |s: &str| make_event(&day_ts(0, s), "gate_allow", "payload-0123456789");
        assert_eq!(append_in_dir(&kb, &ev("00:00:01"), seg_limit, LIMIT).unwrap(), PersistMode::Durable);
        assert_eq!(append_in_dir(&kb, &ev("00:00:02"), seg_limit, LIMIT).unwrap(), PersistMode::Relaxed);
        assert_eq!(append_in_dir(&kb, &ev("00:00:03"), seg_limit, LIMIT).unwrap(), PersistMode::Durable);
        assert_eq!(append_in_dir(&kb, &ev("00:00:04"), seg_limit, LIMIT).unwrap(), PersistMode::Relaxed);
        assert_eq!(append_in_dir(&kb, &ev("00:00:05"), seg_limit, LIMIT).unwrap(), PersistMode::Durable);

        let today = util::today_iso();
        let arch0 = format!("telemetry.{today}.jsonl");
        let arch1 = format!("telemetry.{today}.1.jsonl");
        assert!(kb.join(&arch0).is_file());
        assert!(kb.join(&arch1).is_file());
        assert!(kb.join(LIVE).is_file());

        // Unrelated file is untouched while oldest archives are pruned under global limit.
        fs::write(kb.join("telemetry.other.jsonl"), b"ignore\n").unwrap();
        let cap = line_len * 3 + 4;
        assert_eq!(append_in_dir(&kb, &ev("00:00:06"), seg_limit, cap).unwrap(), PersistMode::Durable);
        assert!(!kb.join(&arch0).exists());
        assert!(!kb.join(&arch1).exists());
        assert!(kb.join(LIVE).is_file());
        assert!(kb.join("telemetry.other.jsonl").is_file());

        let snap = snapshot(&cfg, &day_ts(0, "00:00:00")).unwrap();
        assert_eq!(snap.events.len(), 2);
        assert!(snap.coverage.lost_through.is_some());

        // 30-day pruning preserves historical review_done from legacy segment before removal.
        let fix_age = Fixture::new("prune-age");
        let kb_age = fix_age.kb();
        let cfg_age = fix_age.cfg();
        let old_review = make_event(&day_ts(35, "00:00:00"), REVIEW_DONE, "old");
        let keep_day = format!("telemetry.{}.jsonl", &day_ts(30, "00:00:00")[..10]);
        fix_age.write_rows(LEGACY, &[old_review.clone()]);
        fix_age.write_rows(&keep_day, &[make_event(&day_ts(30, "00:00:00"), "quote_pass", "k")]);
        fix_age.write_rows(LIVE, &[make_event(&day_ts(1, "00:00:00"), "search_call", "y")]);
        fs::write(kb_age.join("telemetry.other.jsonl"), b"keep\n").unwrap();

        append(&cfg_age, &make_event(&day_ts(0, "00:00:00"), "gate_allow", "now")).unwrap();
        assert!(!kb_age.join(LEGACY).exists());
        assert!(kb_age.join(&keep_day).is_file());
        assert!(kb_age.join("telemetry.other.jsonl").is_file());
        let aged = snapshot(&cfg_age, &day_ts(7, "00:00:00")).unwrap();
        assert!(aged.coverage.complete);
        assert_eq!(aged.last_review.as_deref(), Some(old_review.ts.as_str()));
    }

    #[test]
    fn concurrent_writers_and_readers_do_not_drop_events_or_leave_temp_files() {
        let fix = Fixture::new("contention");
        let cfg = fix.cfg();
        append(&cfg, &make_event(&day_ts(1, "00:00:00"), "search_call", "seed")).unwrap();

        let root = &fix.0;
        let since = day_ts(1, "00:00:00");
        let today = day_ts(0, "00:00:00");
        thread::scope(|s| {
            for worker in 0..4 {
                let ts = today.as_str();
                let worker_root = root.clone();
                s.spawn(move || {
                    let worker_cfg = {let mut cfg=Config::default();cfg.root=worker_root;cfg.index_rel=".kb/state.sqlite".into();cfg};
                    for n in 0..8 {
                        let ev = make_event(ts, "gate_allow", &format!("w{worker}-{n}"));
                        append(&worker_cfg, &ev).unwrap();
                    }
                });
            }
            for _ in 0..2 {
                let start = since.as_str();
                let reader_root = root.clone();
                s.spawn(move || {
                    let reader_cfg = {let mut cfg=Config::default();cfg.root=reader_root;cfg.index_rel=".kb/state.sqlite".into();cfg};
                    for _ in 0..4 {
                        let snap = snapshot(&reader_cfg, start).unwrap();
                        assert_eq!(snap.coverage.malformed, 0);
                        assert!(snap.events.iter().any(|e| e.event == "search_call"));
                    }
                });
            }
        });

        let final_snap = snapshot(&cfg, &since).unwrap();
        assert!(final_snap.coverage.complete);
        assert_eq!(final_snap.coverage.malformed, 0);
        assert_eq!(final_snap.coverage.empty, 0);
        assert!(final_snap.coverage.lost_through.is_none());
        assert_eq!(
            final_snap.events.iter().filter(|e| e.event == "gate_allow").count(),
            32
        );
        assert_eq!(
            final_snap.events.iter().filter(|e| e.event == "search_call").count(),
            1
        );
        assert!(!fs::read_dir(fix.kb())
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().ends_with(".tmp")));
    }
}
