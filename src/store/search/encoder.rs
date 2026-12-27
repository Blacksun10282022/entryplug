//! A trusted, local helper. Neither the search DB nor an MCP request can name executable code.
use crate::config::Config;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

pub(super) type Result<T> = std::result::Result<T, &'static str>;
pub(super) const MAX_DIM: usize = 4096;
const BAD_CONFIG: &str = "set absolute trusted ENTRYPLUG_PYTHON, ENTRYPLUG_ENCODER, ENTRYPLUG_TOKENIZER, ENTRYPLUG_MODEL outside the content root";
const BAD_RESPONSE: &str = "invalid local encoder response";
const OFFLINE: &str = "local encoder unavailable (requires a trusted single-file ONNX model and compatible output)";
const MAX_REPLY: u64 = 16 * 1024 * 1024;

#[derive(PartialEq)]
struct Settings {
    paths: [PathBuf; 4],
    stamps: Vec<(SystemTime, u64)>,
    prefix: String,
    device: String,
    batch: usize,
}

fn local_file(root: &Path, path: &Path) -> Result<PathBuf> {
    let inside = |candidate: &Path| {
        let root = crate::util::clean_path(root);
        let p = crate::util::clean_path(candidate);
        p.starts_with(&root) || (cfg!(windows) && crate::util::posix_str(&p).to_lowercase().starts_with(&(crate::util::posix_str(&root).to_lowercase()+"/")))
    };
    if !path.is_absolute() || inside(path) || path.to_string_lossy().starts_with(r"\\") || path.to_string_lossy().starts_with("//") {
        return Err(BAD_CONFIG);
    }
    let real = fs::canonicalize(path).map_err(|_| BAD_CONFIG)?;
    if !real.is_file() || inside(&real) || crate::util::posix_str(&real).starts_with("//") {
        return Err(BAD_CONFIG);
    }
    // Preserve a virtualenv's python symlink. Launch with an isolated import path and trusted cwd.
    Ok(path.to_owned())
}

// An installer can opt one workspace into a host profile. Read it only beside the
// installed executable, never from a worktree, MCP argument, or search index.
fn host_profile(root: &Path) -> Option<HashMap<String, String>> {
    let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let bin = PathBuf::from(std::env::var_os(home)?).join(".local/bin");
    if !bin.is_absolute() { return None; }
    let installed = bin.join(format!("plug{}", std::env::consts::EXE_SUFFIX));
    let exe = fs::canonicalize(std::env::current_exe().ok()?).ok()?;
    if exe != fs::canonicalize(&installed).ok()? || exe.starts_with(root) { return None; }
    let file = bin.join("plug.semantic.json");
    let info = fs::symlink_metadata(&file).ok()?;
    let real = fs::canonicalize(&file).ok()?;
    if !info.is_file() || info.len() > 16384 || real.parent() != exe.parent() || real.starts_with(root) { return None; }
    let values: HashMap<String, String> = serde_json::from_slice(&fs::read(real).ok()?).ok()?;
    let project = Path::new(values.get("project")?);
    if !project.is_absolute() || fs::canonicalize(project).ok()? != root { return None; }
    Some(values)
}

impl Settings {
    fn read(cfg: &Config, flags: &HashMap<&str, &str>) -> Result<Self> {
        let root = fs::canonicalize(&cfg.root).map_err(|_| BAD_CONFIG)?;
        // Never combine a partially configured runtime with an unrelated profile.
        let explicit = ["python","encoder","tokenizer","model"].iter().any(|k|
            flags.contains_key(k) || std::env::var_os(format!("ENTRYPLUG_{}", k.to_ascii_uppercase())).is_some());
        let host = if explicit { None } else { host_profile(&root) };
        let get = |name: &str, default: &str| {
            flags.get(name).map(|v| v.to_string())
                .or_else(|| std::env::var(format!("ENTRYPLUG_{}",name.to_ascii_uppercase().replace('-', "_"))).ok())
                .or_else(|| host.as_ref()?.get(name).cloned())
                .unwrap_or_else(|| default.to_string())
        };
        let file = |k| local_file(&root, Path::new(&get(k, "")));
        let paths = [file("python")?, file("encoder")?, file("tokenizer")?, file("model")?];
        let mut stamps = Vec::new();
        for p in &paths {
            let meta = fs::metadata(p).map_err(|_| BAD_CONFIG)?;
            stamps.push((meta.modified().map_err(|_| BAD_CONFIG)?, meta.len()));
        }
        if !(1..(1u64 << 31)).contains(&stamps[3].1) { return Err("use a single-file ONNX model smaller than 2 GiB"); }
        let (prefix, device) = (get("prefix", "e5"), get("device", "auto"));
        let batch = get("batch-size", "16").parse().ok().filter(|n| (1..=64).contains(n)).ok_or("batch-size must be 1..64")?;
        if !matches!(device.as_str(), "auto" | "cpu" | "cuda") || !matches!(prefix.as_str(), "e5" | "none") {
            return Err("invalid --device or --prefix");
        }
        Ok(Self { paths, stamps, prefix, device, batch })
    }

    fn fingerprint(&self) -> Result<String> {
        let mut digest = Sha256::new();
        digest.update(b"entryplug-passage-v2/single-file/e5-mean-or-dense/");
        digest.update(crate::store::SCHEMA_VERSION.as_bytes());
        digest.update(self.prefix.as_bytes());
        for path in &self.paths[1..] {
            let mut file = File::open(path).map_err(|_| BAD_CONFIG)?;
            let mut part = Sha256::new();
            io::copy(&mut file, &mut part).map_err(|_| BAD_CONFIG)?;
            digest.update(part.finalize());
        }
        Ok(hex::encode(digest.finalize()))
    }
}

#[derive(Deserialize)]
pub(super) struct Reply {
    pub vectors: Vec<Vec<f32>>,
    pub device: String,
}

struct Process {
    child: Arc<Mutex<Child>>,
    requests: SyncSender<(Vec<u8>, SyncSender<Vec<u8>>)>,
}

impl Drop for Process {
    fn drop(&mut self) {
        Self::stop(&self.child);
    }
}

impl Process {
    fn stop(child: &Mutex<Child>) {
        if let Ok(mut child) = child.lock() { let _ = child.kill(); let _ = child.wait(); }
    }
    fn spawn(s: &Settings) -> Result<Self> {
        let [python, script, tokenizer, model] = &s.paths;
        let mut child = Command::new(python).args(["-I", "-B", "-X", "utf8"]).arg(script)
            .current_dir(script.parent().ok_or(BAD_CONFIG)?)
            .arg("--tokenizer").arg(tokenizer).arg("--model").arg(model)
            .arg("--device").arg(&s.device).arg("--prefix").arg(&s.prefix)
            .arg("--batch-size").arg(s.batch.to_string())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
            .spawn().map_err(|_| OFFLINE)?;
        let mut input = child.stdin.take().ok_or(OFFLINE)?;
        let mut output = BufReader::new(child.stdout.take().ok_or(OFFLINE)?);
        // Rendezvous: a request racing the idle deadline is either consumed
        // by this worker or returned unsent for the new one. Never replay it.
        let (requests, rx) = mpsc::sync_channel::<(Vec<u8>, SyncSender<Vec<u8>>)>(0);
        let child = Arc::new(Mutex::new(child));
        let mut process = Self { child: child.clone(), requests };
        let idle = Duration::from_secs(if s.device == "cuda" { 8 } else { 60 });
        #[cfg(debug_assertions)]
        let idle = std::env::var("PLUG_TEST_IDLE_MS").ok().and_then(|s|s.parse().ok()).map_or(idle,Duration::from_millis);
        // A stalled write as well as a stalled read is subject to the caller's timeout.
        std::thread::Builder::new().spawn(move || {
            // The clock starts only after the previous response has been sent.
            while let Ok((data, sender)) = rx.recv_timeout(idle) {
                let mut buf = Vec::new();
                if input.write_all(&data).and_then(|_| input.flush()).is_err()
                    || output.by_ref().take(MAX_REPLY).read_until(b'\n', &mut buf).is_err()
                    || !buf.ends_with(b"\n") || sender.send(buf).is_err() { break; }
            }
            Self::stop(&child);
        }).map_err(|_| OFFLINE)?;
        // A bounded empty request completes only after the runtime has loaded the model.
        // No user text is sent until the worker and selected provider are ready.
        let ready = process.request(s, &[], "passage")?;
        if s.device != "auto" && ready.device != s.device { return Err(BAD_RESPONSE); }
        Ok(process)
    }

    fn request(&mut self, s: &Settings, texts: &[String], kind: &str) -> Result<Reply> {
        let (tx, rx) = mpsc::sync_channel(1);
        let mut bytes = serde_json::to_vec(&json!({"texts":texts, "kind":kind})).map_err(|_| BAD_RESPONSE)?;
        bytes.push(b'\n');
        if let Err(unsent) = self.requests.send((bytes, tx)) {
            if texts.is_empty() { return Err(OFFLINE); }
            *self = Self::spawn(s)?;
            self.requests.send(unsent.0).map_err(|_| OFFLINE)?;
        }
        let seconds = if texts.is_empty() { 180 } else if kind == "query" { 30 } else { 120 };
        let line = rx.recv_timeout(Duration::from_secs(seconds)).map_err(|_| OFFLINE)?;
        let mut result: Reply = serde_json::from_slice(&line).map_err(|_| BAD_RESPONSE)?;
        if result.vectors.len() != texts.len() || !matches!(result.device.as_str(), "cpu" | "cuda") { return Err(BAD_RESPONSE); }
        if texts.is_empty() { return Ok(result); }
        let dim = result.vectors[0].len();
        if !(1..=MAX_DIM).contains(&dim) { return Err(BAD_RESPONSE); }
        for v in &mut result.vectors {
            let norm = v.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>().sqrt();
            if !norm.is_finite() || norm == 0. || v.len() != dim { return Err(BAD_RESPONSE); }
            for x in v { *x = (f64::from(*x) / norm) as f32; }
        }
        Ok(result)
    }
}

pub(super) struct Encoder {
    settings: Settings,
    pub fingerprint: String,
    process: Option<Process>,
}

impl Encoder {
    pub fn encode(&mut self, texts: &[String], kind: &str) -> Result<Reply> {
        if texts.is_empty() { return Err(BAD_RESPONSE); }
        if self.process.is_none() { self.process = Some(Process::spawn(&self.settings)?); }
        let result = self.process.as_mut().unwrap().request(&self.settings, texts, kind).and_then(|reply| {
            if self.settings.device == "auto" || reply.device == self.settings.device { Ok(reply) } else { Err(BAD_RESPONSE) }
        });
        if result.is_err() { self.process = None; }
        result
    }
}

// The stdio MCP server is serial. Keep one worker warm across calls, never storing queries.
thread_local! { static CLIENT: RefCell<Option<Encoder>> = const { RefCell::new(None) }; }
pub(super) fn using<T>(cfg: &Config, flags: &HashMap<&str, &str>, f: impl FnOnce(&mut Encoder) -> Result<T>) -> Result<T> {
    let settings = Settings::read(cfg, flags)?;
    CLIENT.with_borrow_mut(|slot| {
        if slot.as_ref().is_none_or(|cached| cached.settings != settings) {
            let fingerprint = settings.fingerprint()?;
            *slot = Some(Encoder { settings, fingerprint, process: None });
        }
        f(slot.as_mut().unwrap())
    })
}
pub fn shutdown() { CLIENT.with_borrow_mut(|slot| *slot = None); }
