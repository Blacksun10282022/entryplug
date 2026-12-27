//! Regression coverage for optional local retrieval. Fixtures contain no model weights.
//! A tiny deterministic line-protocol peer tests the process boundary when Python is available.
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
for number, line in enumerate(sys.stdin):
    q = json.loads(line)
    assert (number == 0) == (q['texts'] == [])  # model startup handshake before any text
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
    // Invalid scopes must not reach retrieval or be echoed to telemetry. Exercise
    // the valid, zero-result telemetry path separately so privacy stays covered.
    let bad=f.command().args(["search","private-query","--scope","private-scope","--tool","private-tool"]).output().unwrap();
    assert!(!bad.status.success() && String::from_utf8_lossy(&bad.stderr).contains("unknown scope"));
    f.run(&["search","private-query","--scope","tools","--tool","private-tool"]);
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
    assert_eq!(built["encoded"],4);
    assert_eq!(built["dimension"],2);
    assert_eq!(f.json(&["vectors","build"])["reused"],3);
    let vector = |q:&str| f.json(&["search",q,"--per-doc","1","--mode","vector","--json"]);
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
    assert_eq!(f.json(&["search","luminous","--history","--per-doc","1","--mode","vector","--json"])["rows"].as_array().unwrap().len(),4);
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
    assert_eq!(after["mode"],"lexical");
    assert!(after["fallback"].as_str().unwrap().contains("incomplete vector coverage"));
    assert!(after["rows"].as_array().unwrap().iter().all(|v| v["file"] != "tools/adr/kit/biology.md"));
    assert_eq!(f.json(&["vectors","build"])["encoded"],1);
    fs::remove_file(f.base.join("tools/adr/kit/biology.md")).unwrap();
    f.index();
    assert_eq!(vector("luminous")["rows"].as_array().unwrap().len(),1);
}

// A host installation must work for ordinary clients without trusting repository settings.
#[test]
fn local_profile_requires_installed_binary_and_exact_project() {
    let f = Fixture::new();
    let Some(py) = &f.python else { return; };
    f.run(&["vectors","build"]);
    let bin = f.dir.join(".local/bin");
    fs::create_dir_all(&bin).unwrap();
    let installed = bin.join(format!("plug{}", std::env::consts::EXE_SUFFIX));
    fs::copy(env!("CARGO_BIN_EXE_plug"), &installed).unwrap();
    let file = bin.join("plug.semantic.json");
    let mut spec = json!({"project": f.base, "python": py, "encoder":f.dir.join("encoder.py"),
        "model":f.dir.join("model"), "tokenizer":f.dir.join("tok"), "device":"cpu","prefix":"none"});
    let key = |exe:&std::path::Path,part:bool| -> Value {
        let mut child=Command::new(exe);
        child.current_dir(&f.base).env("USERPROFILE",&f.dir).env("HOME",&f.dir).env_remove("PLUG_ROOT");
        for k in ["PYTHON","ENCODER","MODEL","TOKENIZER","DEVICE","PREFIX","BATCH_SIZE"] {
            child.env_remove(format!("ENTRYPLUG_{k}"));
        }
        if part { child.env("ENTRYPLUG_MODEL",f.dir.join("model")); }
        let out=child.args(["search","luminous","--mode","vector","--json"]).output().unwrap();
        serde_json::from_str(&Fixture::ok(out)).unwrap()
    };
    fs::write(f.base.join("plug.semantic.json"), spec.to_string()).unwrap();
    assert_eq!(key(&installed,false)["mode"], "lexical");
    fs::write(&file, spec.to_string()).unwrap();
    assert_eq!(key(&installed,false)["mode"], "vector");
    assert_eq!(key(&installed,true)["mode"], "lexical");
    assert_eq!(key(std::path::Path::new(env!("CARGO_BIN_EXE_plug")),false)["mode"],"lexical");
    spec["project"]=json!(f.dir);
    fs::write(&file,spec.to_string()).unwrap();
    assert_eq!(key(&installed,false)["mode"], "lexical");
    fs::write(&file,"{").unwrap();
    assert_eq!(key(&installed,false)["mode"], "lexical");
}

#[test]
fn mcp_reuses_worker_and_reloads_exclusions() {
    let f = Fixture::new();
    if f.python.is_none() { return; }
    f.run(&["vectors","build"]);
    let mut server = f.command().arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut output = BufReader::new(server.stdout.take().unwrap());
    let mut send = |id:i64| {
        let req = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"search","arguments":{"mode":"hybrid","query":["luminous","wave"],"format":"json","per_doc":1}}});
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

// A comma-separated scope is one supported union. The CLI, MCP schema,
// fallback and dense filter must agree about which documents it admits.
#[test]
fn combined_scope_and_mcp_validation_preserve_lexical_proposals() {
    let f=Fixture::new();
    fs::create_dir_all(f.base.join("proposals/pending")).unwrap();
    fs::write(f.base.join("proposals/pending/change.md"),
        "---\ntarget: tools/adr/kit/biology.md\n---\n## Why\nwave proposalmarker private-fixture\n").unwrap();
    f.index();
    let combined=|mode|f.json(&["search","wave","--scope","tools,logs","--mode",mode,"--json"]);
    let plain=combined("lexical");
    assert_eq!(plain["total"],2);
    let has=|result:&Value,scope:&str|result["rows"].as_array().unwrap().iter().any(|row|row["scope"]==scope);
    assert!(has(&plain,"tools") && has(&plain,"logs"));
    let fallback=combined("hybrid");
    assert_eq!(fallback["mode"],"lexical");
    assert_eq!(fallback["rows"],plain["rows"]);
    assert!(has(&f.json(&["search","proposalmarker","--scope","all","--json"]),"proposals"));
    let direct=f.json(&["search","proposalmarker","--scope","proposals","--mode","vector","--json"]);
    assert!(has(&direct,"proposals"));
    assert_eq!(direct["mode"],"lexical");

    let mut child=f.command().arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut input=child.stdin.take().unwrap();
    writeln!(input,"{}",json!({"jsonrpc":"2.0","id":0,"method":"tools/list"})).unwrap();
    for (i,scope) in [json!("tools,logs"),json!("misspelling"),json!(false),Value::Null].into_iter().enumerate() {
        writeln!(input,"{}",json!({"jsonrpc":"2.0","id":i+1,"method":"tools/call",
            "params":{"name":"search","arguments":{"query":"wave","scope":scope,"format":"json"}}})).unwrap();
    }
    drop(input);
    let messages:Vec<Value>=Fixture::ok(child.wait_with_output().unwrap()).lines().map(|l|serde_json::from_str(l).unwrap()).collect();
    assert_eq!(messages.len(),5);
    let scopes=messages[0]["result"]["tools"][0]["inputSchema"]["properties"]["scope"]["enum"].as_array().unwrap();
    assert!(scopes.contains(&json!("tools,logs")) && scopes.contains(&json!("proposals")));
    let output:Value=serde_json::from_str(messages[1]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(output["rows"],plain["rows"]);
    for msg in &messages[2..] {
        assert_eq!(msg["result"]["isError"],true);
        assert!(msg["result"]["content"][0]["text"].as_str().unwrap().contains("unknown scope"));
    }
    if f.python.is_some() {
        // The deterministic peer rejects any private-fixture input. This includes
        // the proposal's reasoning as well as the existing private fact.
        f.run(&["vectors","build","--scope","all"]);
        for mode in ["vector","hybrid"] {
            let result=combined(mode);
            assert_eq!(result["mode"],mode);
            assert!(has(&result,"tools") && has(&result,"logs") && !has(&result,"proposals"));
        }
        let all=f.json(&["search","proposalmarker","--scope","all","--mode","hybrid","--json"]);
        assert!(has(&all,"proposals"));
        assert!(all["semantic_limits"].as_str().unwrap().contains("proposals"));
    }
    writeln!(fs::OpenOptions::new().append(true).open(f.base.join("plug.yaml")).unwrap(),
             "\nexclude: ['tools/adr/kit/**']").unwrap();
    assert_eq!(f.json(&["search","proposalmarker","--scope","all","--no-stale","--json"])["total"],0);
}

// A partial vector cache used to look current as soon as any old row matched.
// New eligible rows now select lexical fallback only for the affected filters.
#[test]
fn partial_cache_is_reported_after_reindex_and_respects_filters() {
    let f=Fixture::new();
    if f.python.is_none() {return;}
    f.run(&["vectors","build","--scope","tools,logs"]);
    fs::write(f.base.join("tools/adr/kit/recent.md"),"freshpassage\n").unwrap();
    f.index();
    for mode in ["vector","hybrid"] {
        let result=f.json(&["search","freshpassage","--scope","tools,logs","--mode",mode,"--no-stale","--json"]);
        assert_eq!(result["mode"],"lexical");
        assert!(result["fallback"].as_str().unwrap().contains("incomplete vector coverage"));
        assert_eq!(result["rows"][0]["file"],"tools/adr/kit/recent.md");
    }
    let existing=f.json(&["search","wave","--scope","logs","--mode","vector","--json"]);
    assert_eq!(existing["mode"],"vector");
    f.run(&["vectors","build"]);
    assert_eq!(f.json(&["search","wave","--scope","tools,logs","--mode","vector","--json"])["mode"],"vector");
}

// --no-stale controls warnings only. A changed book, a removed collection and
// an ordinary deleted tool must all disappear before anyone rebuilds the index.
#[test]
fn books_and_ordinary_sources_are_checked_even_with_no_stale() {
    let f=Fixture::new();
    let config=f.base.join("plug.yaml");
    let yaml=fs::read_to_string(&config).unwrap();
    fs::write(&config,format!("{yaml}\nbooks:\n  - path: books\n    sub: books\n")).unwrap();
    let dir=f.base.join("books");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("first.txt"),"shelftoken redactedword\n").unwrap();
    fs::write(dir.join("second.md"),"shelftoken deletedword\n").unwrap();
    fs::write(dir.join("visible.md"),"shelftoken visibleword\n").unwrap();
    f.run(&["index","--books"]);
    assert_eq!(f.json(&["search","shelftoken","--scope","books","--json"])["total"],3);
    fs::write(dir.join("first.txt"),"replacement\n").unwrap();
    fs::remove_file(dir.join("second.md")).unwrap();
    fs::remove_file(f.base.join("tools/adr/kit/biology.md")).unwrap();
    for scope in ["all","books"] {
        let changed=f.json(&["search","shelftoken","--scope",scope,"--json"]);
        assert!(changed["stale"].as_str().unwrap().contains("books"));
        assert_eq!(changed["total"],1);
        assert_eq!(changed["rows"][0]["file"],"books/visible.md");
        let quiet=f.json(&["search","shelftoken","--scope",scope,"--json","--no-stale"]);
        assert!(quiet["stale"].is_null());
        assert_eq!(quiet["rows"],changed["rows"]);
    }
    assert_eq!(f.json(&["search","glowworm","--no-stale","--json"])["total"],0);
    fs::write(config,yaml).unwrap();
    assert_eq!(f.json(&["search","shelftoken","--scope","all","--json","--no-stale"])["total"],0);
}

// Outrank the sole permitted text with more than the SQL candidate budget.
// Neither runtime revocation nor an exclusion may crowd it out of top-k.
#[test]
fn archive_rows_are_filtered_before_the_sql_candidate_budget() {
    let f=Fixture::new();
    Fixture::ok(f.command().env("PLUG_TRACE_SOURCES","").args(["trace","sync"]).output().unwrap());
    let db=rusqlite::Connection::open(f.base.join(".kb/archive-v3.sqlite")).unwrap();
    db.execute_batch("BEGIN").unwrap();
    for i in 0..240 {
        db.execute("INSERT INTO messages VALUES(?,'codex','one','2026-01-02T10:00:23','user',
            'archivebudget archivebudget archivebudget','complete','prompt',?,'fixture','','')",
            rusqlite::params![format!("revoked{i}"),i]).unwrap();
    }
    db.execute("INSERT INTO messages VALUES('survivor','codex','one','2026-01-02T10:00:24','user',?,
        'complete','prompt',241,'fixture','','')",["archivebudget ".to_owned()+&"other ".repeat(80)]).unwrap();
    db.execute_batch("COMMIT").unwrap();
    f.index();
    let search=||f.json(&["search","archivebudget","--scope","logs","--json","--no-stale","-k","1"]);
    let first=search();
    assert_eq!(first["total"],200);
    assert!(first["rows"][0]["file"].as_str().unwrap().contains("revoked"));
    let cfg=f.base.join("plug.yaml");
    let original=fs::read_to_string(&cfg).unwrap();
    // The 240 leaders tie. Compare the bounded pass with a budget larger
    // than the entire result, then hide only its first row to force a refill.
    let full=f.json(&["search","archivebudget","--scope","logs","--json","--no-stale","-k","12"]);
    assert_eq!(full["total"],241);
    assert_eq!(first["rows"][0],full["rows"][0]);
    let top=full["rows"][0]["file"].as_str().unwrap();
    fs::write(&cfg,format!("{original}\nexclude: ['{top}']\n")).unwrap();
    let refilled=search();
    assert_eq!(refilled["total"],200);
    assert_eq!(refilled["rows"][0],full["rows"][1]);
    fs::write(&cfg,format!("{original}\nexclude: ['archive-v3/revoked*']\n")).unwrap();
    assert_eq!(search()["rows"][0]["file"],"archive-v3/survivor.md");
    fs::write(cfg,original).unwrap();
    db.execute("DELETE FROM messages WHERE id LIKE 'revoked%'",[]).unwrap();
    assert_eq!(search()["rows"][0]["file"],"archive-v3/survivor.md");
}

#[test]
fn physical_archive_exclusion_revokes_a_custom_cache_root_before_reindexing() {
    let f=Fixture::new();
    let config=f.base.join("plug.yaml");
    let original=fs::read_to_string(&config).unwrap().replace(".kb/state.sqlite","local/state.sqlite");
    fs::write(&config,&original).unwrap();
    Fixture::ok(f.command().env("PLUG_TRACE_SOURCES","").args(["trace","sync"]).output().unwrap());
    let db=rusqlite::Connection::open(f.base.join("local/archive-v3.sqlite")).unwrap();
    db.execute("INSERT INTO messages VALUES('physical','codex','one','2026-01-02T10:00:24','user',
        'physicalarchiveentry','complete','prompt',1,'fixture','','')",[]).unwrap();
    f.index();
    let query=||f.json(&["search","physicalarchiveentry","--scope","logs","--json","--no-stale"]);
    let catchup=||f.command().args(["catchup","--id","physical","--json"]).output().unwrap();
    assert_eq!(query()["total"],1);
    assert!(Fixture::ok(catchup()).contains("physicalarchiveentry"));
    for excluded in ["local/archive-v3.sqlite","archive-v3/messages.md"] {
        fs::write(&config,format!("{original}\nexclude: ['{excluded}']\n")).unwrap();
        assert_eq!(query()["total"],0);
        let call=catchup();
        assert!(!call.status.success() && call.stdout.is_empty());
        assert!(String::from_utf8_lossy(&call.stderr).contains("current policy"));
    }
    f.index();
    fs::write(config,original).unwrap();
    assert_eq!(query()["total"],0, "the excluded projection must be gone");
    assert!(Fixture::ok(catchup()).contains("physicalarchiveentry"),"native history is preserved");
}

// Block the peer after it accepts a query. The next MCP request then queues
// while the worker is busy, independent of the test driver's scheduling.
fn queued_worker_test(expire: bool) {
    use std::time::{Duration, Instant};
    let f = Fixture::new();
    if f.python.is_none() { return; }
    let peer = PEER.replace("q = json.loads(line)", r#"q = json.loads(line)
    if q['kind'] == 'query':
        import time
        with pathlib.Path('received').open('a') as log:
            log.write(json.dumps(q['texts']) + '\n')
        if q['texts'] == ['slow']:
            pathlib.Path('inflight').touch()
            end = time.monotonic() + 20
            while not pathlib.Path('resume').exists():
                assert time.monotonic() < end
                time.sleep(.01)"#);
    fs::write(f.dir.join("encoder.py"), peer).unwrap();
    let starts = || fs::read_to_string(f.dir.join("starts")).unwrap().lines().count();
    f.run(&["vectors", "build"]);
    assert_eq!(starts(), 1);

    let mut cmd = f.command();
    cmd.env_remove("PLUG_TEST_IDLE_MS");
    if expire { cmd.env("PLUG_TEST_IDLE_MS", "1600"); }
    let mut server = cmd.arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut output = BufReader::new(server.stdout.take().unwrap());
    let mut send = |id: u64, mode: &str, query: &str| {
        let req = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"search","arguments":{"mode":mode,"query":query,"format":"json"}}});
        writeln!(server.stdin.as_mut().unwrap(), "{req}").unwrap();
    };
    let mut receive = |id: u64, mode: &str| {
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], id);
        let result: Value = serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(result["mode"], mode, "{result}");
    };

    send(1, "vector", "slow");
    let deadline = Instant::now() + Duration::from_secs(15);
    while !f.dir.join("inflight").exists() {
        assert!(Instant::now() < deadline, "encoder did not receive the first query");
        std::thread::sleep(Duration::from_millis(10));
    }
    let next = if expire { "lexical" } else { "vector" };
    send(2, next, "wave");
    // Only the expiry arm uses a short clock. It has a lower bound for
    // in-flight work, never an upper bound on two full MCP searches.
    if expire { std::thread::sleep(Duration::from_millis(2200)); }
    fs::write(f.dir.join("resume"), "").unwrap();
    receive(1, "vector");
    receive(2, next);
    assert_eq!(starts(), 2);
    if expire {
        for id in 3..=7 {
            std::thread::sleep(Duration::from_millis(400));
            send(id, "lexical", "wave");
            receive(id, "lexical");
        }
        assert_eq!(starts(), 2);
        send(8, "vector", "wave");
        receive(8, "vector");
        assert_eq!(starts(), 3);
    }
    drop(server.stdin.take());
    assert!(server.wait().unwrap().success());
    let requests = fs::read_to_string(f.dir.join("received")).unwrap();
    assert_eq!(requests.lines().collect::<Vec<_>>(), [r#"["slow"]"#, r#"["wave"]"#]);
    assert_eq!(output.read_line(&mut String::new()).unwrap(), 0, "unexpected extra reply");
}

#[test]
fn queued_vector_queries_reuse_worker_and_arrive_once() {
    queued_worker_test(false);
}

#[test]
#[cfg(debug_assertions)]
fn idle_worker_restarts_after_slow_response_even_with_lexical_activity() {
    queued_worker_test(true);
}
