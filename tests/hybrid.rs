//! Regression coverage for optional local retrieval. Fixtures contain no model weights.
//! A tiny deterministic line-protocol peer tests the process boundary when Python is available.
use rusqlite::Connection;
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

const PEER: &str = r#"
import json, pathlib, sys
assert sys.flags.isolated
with pathlib.Path('starts').open('a') as f:
    f.write('started\n')
for line in sys.stdin:
    q = json.loads(line)
    assert all('private-fixture' not in s for s in q['texts'])
    def vector(text):
        if text == 'invalidresponse': return [0,0]
        if 'glowworm' in text or 'luminous' in text: return [3,0]
        if 'wave' in text: return [1,10]
        return [0,9]
    print(json.dumps(dict(device='cpu', vectors=[vector(t) for t in q['texts']])), flush=True)
"#;

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Fixture {
    dir: PathBuf,
    base: PathBuf,
    python: Option<String>,
}
impl Drop for Fixture {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.dir); }
}
impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("plug-vec-{}-{}",std::process::id(),NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir(&dir).unwrap();
        let base = dir.join("base");
        for part in ["self/records","self/memory","self/facts","tools/adr/kit","logs"] {
            fs::create_dir_all(base.join(part)).unwrap();
        }
        let config = include_str!("../example-en/plug.yaml").to_string() + "\nlogs: logs\n";
        fs::write(base.join("plug.yaml"), config).unwrap();
        fs::write(base.join("self/facts/skip.md"), "private-fixture\n").unwrap();
        fs::write(base.join("self/memory/draft.md"), "---\nstatus: candidate\n---\nwave\n").unwrap();
        fs::write(base.join("self/records/2026-01-01-old.md"), "---\ntool: adr\nsituation: ocean\nverdict: Wait\n---\n## Basis\nwave\n").unwrap();
        fs::write(base.join("self/records/2026-01-03-new.md"), "---\ntool: adr\nsituation: ocean\nverdict: Move\nchosen: sail\noutcome: success\nsupersedes: 2026-01-01-old.md\ntopic: sea\n---\n## Basis\nwave\n").unwrap();
        fs::write(base.join("tools/adr/kit/biology.md"), "field ".repeat(48) + "glowworm\n").unwrap();
        fs::write(base.join("logs/2026-01-02.md"), "## Entry\nwave journal\n").unwrap();
        fs::write(dir.join("encoder.py"), PEER).unwrap();
        fs::write(dir.join("model"), "test-model").unwrap();
        fs::write(dir.join("tok"), "test-tokenizer").unwrap();
        let python = ["python", "python3"].iter().find_map(|exe| {
            let out = Command::new(exe).args(["-I", "-c", "import sys;print(sys.executable)"]).output().ok()?;
            out.status.success().then(||String::from_utf8_lossy(&out.stdout).trim().to_owned())
        });
        let fixture = Self { dir, base, python };
        fixture.index();
        fixture
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_plug"));
        cmd.current_dir(&self.base).env_remove("PLUG_ROOT").env_remove("PLUG_PROBE")
            .env("ENTRYPLUG_ENCODER", self.dir.join("encoder.py"))
            .env("ENTRYPLUG_MODEL", self.dir.join("model"))
            .env("ENTRYPLUG_TOKENIZER", self.dir.join("tok"))
            .env("ENTRYPLUG_PYTHON", self.python.as_deref().unwrap_or(""))
            .env("ENTRYPLUG_DEVICE","cpu").env("ENTRYPLUG_BATCH_SIZE","2").env("ENTRYPLUG_PREFIX","none");
        cmd
    }
    fn ok(out: Output) -> String {
        assert!(out.status.success(), "stdout {} stderr {}",String::from_utf8_lossy(&out.stdout),String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }
    fn run(&self, args:&[&str]) -> String { Self::ok(self.command().args(args).output().unwrap()) }
    fn json(&self, args:&[&str]) -> Value { serde_json::from_str(&self.run(args)).unwrap() }
    fn index(&self) {
        self.run(&["index"]);
        // Supply the same isolated passage fixture when testing the retrieval branch against a pre-v3 index.
        let db = Connection::open(self.base.join(".kb/state.sqlite")).unwrap();
        if db.prepare("SELECT body FROM passage_text").is_err() {
            db.execute_batch("CREATE TABLE passage_text(rowid INTEGER PRIMARY KEY,body TEXT NOT NULL);
                INSERT INTO passage_text SELECT rowid,excerpt FROM chunks;
                UPDATE passage_text SET body='glowworm' WHERE rowid IN (SELECT rowid FROM chunks WHERE file LIKE '%biology.md');
                CREATE TRIGGER fixture_publish AFTER INSERT ON chunks BEGIN
                    INSERT OR REPLACE INTO passage_text VALUES(new.rowid,new.excerpt);
                END;").unwrap();
        }
    }
}

#[test]
fn lexical_compatibility_safe_telemetry_and_fallback() {
    let f = Fixture::new();
    let q = f.json(&["search","wave","--json"]);
    assert_eq!(q["mode"], "lexical");
    assert_eq!(q["rows"].as_array().unwrap().len(), 1);
    assert_eq!(q["rows"][0]["chosen"], "sail");
    assert!(f.run(&["search","wave","--view","spine"]).contains("chosen: sail"));
    assert_eq!(f.json(&["search","wave","--json","--history"])["rows"].as_array().unwrap().len(), 3);
    let fallback = f.json(&["search","wave","--mode","hybrid","--json"]);
    assert_eq!(fallback["mode"], "lexical");
    assert!(fallback["fallback"].is_string());
    assert_eq!(fallback["rows"], q["rows"]);
    f.run(&["search","private-query","--scope","private-scope","--tool","private-tool"]);
    let log = fs::read_to_string(f.base.join(".kb/telemetry.jsonl")).unwrap();
    assert!(log.contains("zero_hit") && log.contains("search_call") && !log.contains("private-") && !log.contains("wave"));
    assert!(!f.base.join(".kb/vectors.sqlite").exists());
}

#[test]
fn retrieval_filters_incremental_build_and_invalidation() {
    let f = Fixture::new();
    if f.python.is_none() { eprintln!("local protocol test requires Python"); return; }
    fs::write(f.base.join("encoder.py"),PEER).unwrap();
    let bad = f.command().args(["vectors","build","--encoder"]).arg(f.base.join("encoder.py")).output().unwrap();
    assert!(!bad.status.success());
    let built = f.json(&["vectors","build","--scope","tools,logs"]);
    assert_eq!(built["encoded"],3);
    assert_eq!(built["dimension"],2);
    assert_eq!(f.json(&["vectors","build"])["reused"],2);
    let vector = |q:&str| f.json(&["search",q,"--mode","vector","--json"]);
    let semantic = vector("luminous");
    assert_eq!(semantic["mode"], "vector", "{semantic}");
    assert_eq!(semantic["rows"][0]["file"],"tools/adr/kit/biology.md");
    assert_eq!(semantic["rows"].as_array().unwrap().len(),2);
    assert_eq!(f.json(&["search","luminous","--mode","hybrid","--json"])["rows"][0]["file"], "tools/adr/kit/biology.md");
    let log = f.json(&["search","luminous","--scope","logs","--mode","vector","--json"]);
    assert_eq!(log["mode"],"vector");
    assert_eq!(log["rows"][0]["scope"],"logs");
    let filtered = f.json(&["search","luminous","--date-from","2026-01-02","--date-to","2026-01-04","--tool","adr","--kind","record","--series","sea","-k","1","--mode","vector","--json"]);
    assert_eq!(filtered["rows"][0]["chosen"],"sail");
    assert_eq!(f.json(&["vectors","build","--history"])["encoded"],2);
    assert_eq!(vector("luminous")["rows"].as_array().unwrap().len(),2);
    assert_eq!(f.json(&["search","luminous","--history","--mode","vector","--json"])["rows"].as_array().unwrap().len(),4);
    assert_eq!(vector("invalidresponse")["mode"],"lexical");
    fs::write(f.dir.join("model"), "modified").unwrap();
    assert_eq!(vector("luminous")["mode"],"lexical");
    fs::write(f.dir.join("model"), "test-model").unwrap();
    fs::write(f.base.join("tools/adr/kit/biology.md"), "changed\n").unwrap();
    let stale = vector("luminous");
    assert!(stale["stale"].is_string());
    assert!(stale["rows"].as_array().unwrap().iter().all(|v| v["file"] != "tools/adr/kit/biology.md"));
    f.index();
    let after = vector("luminous");
    assert!(after["rows"].as_array().unwrap().iter().all(|v| v["file"] != "tools/adr/kit/biology.md"));
    assert_eq!(f.json(&["vectors","build"])["encoded"],1);
    fs::remove_file(f.base.join("tools/adr/kit/biology.md")).unwrap();
    f.index();
    assert_eq!(vector("luminous")["rows"].as_array().unwrap().len(),1);
}

#[test]
fn mcp_reuses_worker_and_reloads_exclusions() {
    let f = Fixture::new();
    if f.python.is_none() { return; }
    f.run(&["vectors","build"]);
    let mut server = f.command().arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut output = BufReader::new(server.stdout.take().unwrap());
    let mut send = |id:i64| {
        let req = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"search","arguments":{"mode":"hybrid","query":["luminous","wave"],"format":"json"}}});
        writeln!(server.stdin.as_mut().unwrap(),"{req}").unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let res:Value = serde_json::from_str(&line).unwrap();
        serde_json::from_str::<Value>(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let first = send(1);
    assert_eq!(first["mode"],"hybrid");
    assert_eq!(first["rows"][0]["file"],"tools/adr/kit/biology.md");
    assert_eq!(first["rows"][1]["chosen"],"sail");
    let mut cfg = fs::OpenOptions::new().append(true).open(f.base.join("plug.yaml")).unwrap();
    writeln!(cfg,"\nexclude: ['tools/adr/kit/**']").unwrap();
    let second = send(2);
    assert_eq!(second["rows"].as_array().unwrap().len(),1);
    assert_eq!(second["rows"][0]["chosen"],"sail");
    drop(server.stdin.take());
    assert!(server.wait().unwrap().success());
    assert_eq!(fs::read_to_string(f.dir.join("starts")).unwrap().lines().count(),2);
}
