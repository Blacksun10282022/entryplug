//! The local event journal. Keep the live filename for old tools and ingest
//! both legacy segments without copying, replaying, or deduplicating rows.
//! An archive contains a closed local day or a full segment of a busy day.
//! An OS lock serializes appends, rollover, collection and report snapshots.
//! The manifest remembers completion independently of expiring event files.
//! Missing or shortened files have a high-water time, so a report overlapping
//! lost data cannot claim complete coverage. Counters describe observed rows.
//! There is no write to a user's Markdown or to the rebuildable search index.
//! Errors are propagated to reports. Observability errors never deny a tool.
//! Only regular, exactly named journal files are eligible for collection.
use super::{runtime, telemetry::TelemetryEvent};
use crate::{config::Config, util};
use chrono::{Duration, NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};
use sha2::{Digest,Sha256};
use std::{collections::BTreeMap, fs, io::{self, BufRead, BufReader, Write}, path::Path};

const LIVE: &str = "telemetry.jsonl";
const STATE: &str = "telemetry-state.json";
const SEGMENT: u64 = 5 * 1024 * 1024;
const LIMIT: u64 = 100 * 1024 * 1024;

#[derive(Serialize, Deserialize, Default, PartialEq)]
struct Manifest {
    // Relative filename -> (byte count, newest event, order-independent row checksum).
    files: BTreeMap<String, (u64, String, u64)>,
    last_review: Option<String>, lost_through: Option<String>,
}
#[derive(Serialize, Default, Debug)]
pub struct Coverage {
    pub complete: bool, pub files: usize, pub malformed: usize, pub empty: usize,
    pub requested_from: String, pub requested_to: String, pub observed_from: Option<String>, pub observed_to: Option<String>,
    pub lost_through: Option<String>,
}
#[derive(Default)]
pub struct Snapshot {
    pub events: Vec<TelemetryEvent>, pub coverage: Coverage, pub last_review: Option<String>,
}
fn known(name: &str) -> bool {
    if matches!(name, LIVE | "telemetry.jsonl.1") { return true; }
    let Some(tail) = name.strip_prefix("telemetry.").and_then(|s|s.strip_suffix(".jsonl")) else { return false };
    let (day,seq) = tail.split_once('.').unwrap_or((tail,"0"));
    day.len()==10 && NaiveDate::parse_from_str(day,"%Y-%m-%d").is_ok() && seq.parse::<u32>().is_ok()
}
fn newer(dst: &mut Option<String>, ts: &str) {
    if dst.as_deref().is_none_or(|s|ts>s) { *dst=Some(ts.into()); }
}
// This checksum distinguishes a pure file split from missing history. It is
// not an event identity. Two equal rows contribute twice, even in one second.
fn checksum(row: &[u8]) -> u64 { u64::from_le_bytes(Sha256::digest(row)[..8].try_into().unwrap()) }
impl Manifest {
    fn sum(&self) -> u64 { self.files.values().fold(0u64, |sum,f|sum.wrapping_add(f.2)) }
    fn scan(&mut self, dir: &Path, since: Option<&str>, out: &mut Snapshot) -> io::Result<()> {
        let before=self.sum();
        let mut lost=None;
        let mut old = std::mem::take(&mut self.files);
        let c = &mut out.coverage;
        for item in fs::read_dir(dir)? {
            let item = item?;
            let name = item.file_name().to_string_lossy().into_owned();
            if !known(&name) { continue; }
            if !item.file_type()?.is_file() { return Err(io::Error::other("invalid telemetry file type")); }
            let size = item.metadata()?.len();
            if let Some((bytes, last, sum)) = old.remove(&name) {
                if bytes>size { newer(&mut lost,&last); }
                if since.is_none() && size==bytes { self.files.insert(name,(size,last,sum)); continue; }
            }
            c.files+=1;
            let mut last = String::new();
            let mut sum = 0u64;
            for row in BufReader::new(fs::File::open(item.path())?).split(b'\n') {
                let bytes = row?;
                sum=sum.wrapping_add(checksum(bytes.strip_suffix(b"\r").unwrap_or(&bytes)));
                let Ok(e) = serde_json::from_slice::<TelemetryEvent>(&bytes) else { c.malformed+=1; continue };
                if e.ts.len()!=19 || NaiveDateTime::parse_from_str(&e.ts,"%Y-%m-%dT%H:%M:%S").is_err() || e.event.is_empty() { c.malformed+=1; continue; }
                if e.event=="review_done" { newer(&mut self.last_review,&e.ts); }
                if e.ts>last { last.clone_from(&e.ts); }
                if c.observed_from.as_ref().is_none_or(|s|e.ts<*s) { c.observed_from=Some(e.ts.clone()); }
                newer(&mut c.observed_to,&e.ts);
                if since.is_some_and(|start|e.ts.as_str()>=start) { out.events.push(e); }
            }
            if last.is_empty() { c.empty+=1; }
            self.files.insert(name,(size,last,sum));
        }
        if self.sum()!=before {
            for (_,last,_) in old.values() { newer(&mut lost,last); }
            if let Some(ts)=lost { newer(&mut self.lost_through,&ts); }
        }
        if let Some(start) = since {
            c.requested_from=start.into();
            c.lost_through=self.lost_through.clone();
            c.complete=c.malformed==0 && c.empty==0 && c.observed_from.as_deref().is_some_and(|t|t<=start)
                && c.lost_through.as_deref().is_none_or(|t|t<start);
            out.events.sort_by(|a,b|a.ts.cmp(&b.ts));
        }
        Ok(())
    }
    fn append(&mut self, dir: &Path, event: &TelemetryEvent) -> io::Result<()> {
        let mut line=serde_json::to_vec(event)?;
        let incoming=checksum(&line);
        line.push(b'\n');
        let live=dir.join(LIVE);
        let (mut bytes,last,mut sum)=self.files.remove(LIVE).unwrap_or_default();
        let date=&event.ts[..10];
        if bytes>0 && (last.get(..10)!=Some(date) || bytes+line.len() as u64>SEGMENT) {
            let day=last.get(..10).unwrap_or(date);
            let mut name=format!("telemetry.{day}.jsonl");
            let mut n=0;
            while dir.join(&name).try_exists()? { n+=1; name=format!("telemetry.{day}.{n}.jsonl"); }
            fs::rename(&live,dir.join(&name))?;
            self.files.insert(name,(bytes,last,sum)); bytes=0; sum=0;
        }
        let mut file=fs::OpenOptions::new().create(true).append(true).read(true).open(&live)?;
        if bytes>0 {
            use std::io::{Seek, SeekFrom, Read};
            file.seek(SeekFrom::End(-1))?;
            let mut end=[0]; file.read_exact(&mut end)?;
            if end[0]!=b'\n' { line.insert(0,b'\n'); }
        }
        file.write_all(&line)?;
        if event.event=="review_done" { file.sync_all()?; newer(&mut self.last_review,&event.ts); }
        self.files.insert(LIVE.into(),(bytes+line.len() as u64,event.ts.clone(),sum.wrapping_add(incoming)));
        self.collect(dir,LIMIT)
    }
    fn collect(&mut self, dir: &Path, limit: u64) -> io::Result<()> {
        let cutoff=(util::today()-Duration::days(30)).to_string();
        let mut total:u64=self.files.values().map(|f|f.0).sum();
        let mut archives:Vec<_>=self.files.iter().filter(|(n,_)|n.as_str()!=LIVE).map(|(n,(b,t,_))|(t.clone(),n.clone(),*b)).collect();
        archives.sort();
        for (last,name,size) in archives {
            if total<=limit && (last.is_empty() || last>=cutoff) { continue; }
            fs::remove_file(dir.join(&name))?;
            self.files.remove(&name);
            newer(&mut self.lost_through,&last);
            total-=size;
        }
        Ok(())
    }
}
fn access(cfg: &Config, since: Option<&str>, append: Option<&TelemetryEvent>) -> io::Result<Snapshot> {
    let dir=cfg.kb_dir();
    let _guard=runtime::state_lock(&dir,"telemetry.lock")?;
    let state=dir.join(STATE);
    let raw=match fs::read(&state) { Ok(b)=>Some(b), Err(e) if e.kind()==io::ErrorKind::NotFound=>None, Err(e)=>return Err(e) };
    // A broken inventory is recoverable. Do not call the gap complete just because files still exist.
    let mut meta:Manifest=raw.as_deref().map(serde_json::from_slice).transpose().unwrap_or_else(|_|Some(Manifest {
        lost_through:Some(util::now_iso()), ..Manifest::default()
    })).unwrap_or_default();
    let completed=dir.join("last-review.json");
    let saved=fs::read(&completed).ok().and_then(|b|serde_json::from_slice::<String>(&b).ok())
        .filter(|s|NaiveDateTime::parse_from_str(s,"%Y-%m-%dT%H:%M:%S").is_ok());
    if let Some(t)=&saved { newer(&mut meta.last_review,t); }
    let mut out=Snapshot::default();
    meta.scan(&dir,since,&mut out)?;
    // Import the last historical completion before a first write can age its segment out.
    if meta.last_review!=saved { runtime::publish(&completed,&meta.last_review)?; }
    if let Some(event)=append {
        meta.append(&dir,event)?;
        if event.event=="review_done" { runtime::publish(&completed,&meta.last_review)?; }
    }
    out.coverage.requested_to=util::now_iso();
    if raw.as_deref()!=Some(&serde_json::to_vec(&meta)?) { runtime::publish(&state,&meta)?; }
    out.last_review=meta.last_review;
    Ok(out)
}
pub fn snapshot(cfg: &Config, since: &str) -> io::Result<Snapshot> { access(cfg,Some(since),None) }
pub fn append(cfg: &Config, event: &TelemetryEvent) -> io::Result<()> { access(cfg,None,Some(event)).map(drop) }
pub fn last_review_ts(cfg: &Config) -> io::Result<Option<String>> { Ok(access(cfg,None,None)?.last_review) }

pub fn mark_reviewed(cfg: &Config, since: &str, topic: Option<&str>) -> io::Result<String> {
    let done = TelemetryEvent { ts:util::now_iso(), event:"review_done".into(), detail:format!("since={} topic={}",since,topic.unwrap_or("all")),
        topic:topic.unwrap_or_default().into(), pilot:String::new(), session_id:None, rule:None, latency_ms:None, hits:None };
    append(cfg,&done)?;
    Ok(done.ts)
}
impl Coverage {
    pub fn summary(&self) -> String {
        let verdict=if self.complete { "complete" } else { "INCOMPLETE (observed counts only)" };
        format!("Coverage: {verdict}, requested {} to {}, retained {} to {}, {} files, {} malformed, {} empty, missing through {}",
            self.requested_from,self.requested_to,self.observed_from.as_deref().unwrap_or("unknown"),self.observed_to.as_deref().unwrap_or("unknown"),
            self.files,self.malformed,self.empty,self.lost_through.as_deref().unwrap_or("none known"))
    }
}
