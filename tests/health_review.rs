//! Public synthetic fixtures. No calls to live pilot sessions.
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{fs, path::PathBuf, process::Command};

struct Repo(PathBuf);
impl Repo {
    fn new(config: &str) -> Self {
        // A single Windows clock tick may be shared by concurrent test threads.
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "ep3-review-{}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        for dir in [".kb", "self/records", "daily"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let repo = Self(root);
        repo.write(
            "plug.yaml",
            &format!("shape_version: 2\noutcome_days: 30\n{config}\n"),
        );
        repo
    }
    fn write(&self, path: &str, value: &str) {
        fs::write(self.0.join(path), value).unwrap();
    }
    fn run(&self, args: &[&str]) -> String {
        let result = Command::new(env!("CARGO_BIN_EXE_plug"))
            .current_dir(&self.0)
            .env_remove("PLUG_ROOT")
            .env("PLUG_TRACE_SOURCES", "")
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success() || (args[0] == "doctor" && result.status.code() == Some(1)),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    }
    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.run(args)).unwrap()
    }
    fn doctor(&self) -> Value {
        self.json(&["doctor", "--json"])
    }
    fn events(&self, names: &[&str]) {
        let ts = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
        let mut rows = String::new();
        for name in names {
            rows += &json!({"ts":ts, "event":name, "pilot":"PrivatePilot", "topic":"PrivateTopic",
                "rule":"PrivateRule", "session_id":"PrivateSession",
                "detail":"entryplug quote verify (self/records/PrivatePath.md): quote not found in PrivateText"}).to_string();
            rows.push('\n');
        }
        self.write(".kb/telemetry.jsonl", &rows);
    }
}
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn check<'a>(report: &'a Value, id: &str) -> &'a Value {
    report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .unwrap()
}
fn metric(c: &Value, name: &str) -> u64 {
    c["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["label"] == name)
        .unwrap()["value"]
        .as_u64()
        .unwrap()
}

#[test]
fn doctor_tracks_effective_due_records_and_requires_a_current_index() {
    let r = Repo::new("");
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let decision = "kind: decision\ntool: adr\nverdict: choice";
    for (id, fields) in [
        ("2001-01-01-a", format!("{decision}\ndue: 2001-01-02")),
        (
            "2001-01-02-b",
            "kind: note\namends: 2001-01-01-a\noutcome: finished".into(),
        ),
        ("2001-01-03-c", format!("{decision}\ndue: 2001-01-04")),
        (
            "2001-01-04-d",
            "kind: note\namends: 2001-01-03-c\ndue: 2999-09-21".into(),
        ),
        (
            "2001-01-05-e",
            format!("{decision}\nstatus: superseded\ndue: 2001-01-06"),
        ),
        ("2001-01-06-f", decision.into()),
        ("2001-01-07-g", "kind: note\ndue: 2001-01-09".into()),
        ("2001-01-08-h", format!("{decision}\ndue: 2999-09-21")),
        (
            "2001-01-09-i",
            "kind: note\namends: 2001-01-08-h\ndue: 2001-01-11".into(),
        ),
        (
            &format!("{today}-invalid"),
            format!("{decision}\ndue: 12/31/2999"),
        ),
    ] {
        r.write(
            &format!("self/records/{id}.md"),
            &format!("---\nsituation: {id}\n{fields}\n---\n"),
        );
    }
    r.run(&["index"]);
    r.write(".kb/last-review.json", &format!("\"{today}T00:00:00\""));
    let report = r.doctor();
    let counts = check(&report, "unchecked_outcomes");
    assert_eq!(counts["status"], "verified", "{report}");
    assert_eq!(metric(counts, "due"), 3);
    assert_eq!(metric(counts, "due notes"), 1);
    assert_eq!(metric(counts, "implicit"), 1);
    assert_eq!(check(&report, "review_state")["status"], "verified");
    let review = r.json(&["review", "--json"]);
    assert_eq!(review["overdue_decisions"].as_array().unwrap().len(), 3);

    r.write("self/records/2001-01-06-f.md", "---\nkind: note\n---\n");
    let stale = r.doctor();
    assert_eq!(check(&stale, "index_parity")["status"], "failed");
    r.run(&["index"]);
    Connection::open(r.0.join(".kb/state.sqlite"))
        .unwrap()
        .execute("DELETE FROM passage_text", [])
        .unwrap();
    let broken = r.doctor();
    assert_eq!(check(&broken, "index_usability")["status"], "failed");
    for report in [&stale, &broken] {
        for id in ["unchecked_outcomes", "review_state"] {
            assert_eq!(check(report, id)["status"], "unknown");
            assert_eq!(check(report, id)["evidence"], json!([]));
        }
    }
}

#[test]
fn doctor_separates_missing_optional_cache_from_unreadable_or_leaking_sources() {
    let r = Repo::new("exclude: ['self/records/hidden.md']");
    r.run(&["index"]);
    assert_eq!(check(&r.doctor(), "excluded_leakage")["status"], "verified");
    let v = r.0.join(".kb/vectors.sqlite");
    let db = Connection::open(&v).unwrap();
    db.execute("CREATE TABLE unrelated(x)", []).unwrap();
    let bad = r.doctor();
    for id in ["index_usability", "index_parity", "duplicate_chunk_ids"] {
        assert_eq!(check(&bad, id)["status"], "verified");
    }
    assert_eq!(check(&bad, "excluded_leakage")["status"], "unknown");
    r.write(
        "index.md",
        "- 2001-01-01 \x60self/records/hidden.md\x60 [adr] (decision)\n",
    );
    assert_eq!(check(&r.doctor(), "excluded_leakage")["status"], "failed");
    db.execute_batch(
        "CREATE TABLE vectors(file TEXT); INSERT INTO vectors VALUES ('self/records/hidden.md');",
    )
    .unwrap();
    r.write("index.md", "");
    assert_eq!(check(&r.doctor(), "excluded_leakage")["status"], "failed");
    drop(db);
    fs::remove_file(&v).unwrap();
    fs::create_dir(&v).unwrap();
    assert_eq!(check(&r.doctor(), "excluded_leakage")["status"], "unknown");
    fs::remove_dir(&v).unwrap();
    fs::write(r.0.join("index.md"), [255]).unwrap();
    assert_eq!(check(&r.doctor(), "excluded_leakage")["status"], "unknown");
    r.write("index.md", "[old](archive-v3/sample.md)\n");
    r.write(".plug-off", "");
    assert_eq!(check(&r.doctor(), "excluded_leakage")["status"], "failed");
}

#[test]
fn review_obeys_exclusions_and_counts_each_visible_log_source_separately() {
    let r = Repo::new("logs: daily\nexclude: ['daily/2022-11-03.md', 'logs/2022-11-04.md', 'archive-v3/hidden.md']");
    for n in [1, 2, 3, 4] {
        r.write(&format!("daily/2022-11-0{n}.md"), "H3");
    }
    fs::create_dir(r.0.join("daily/2022-11-05.md")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        r.0.join("daily/2022-11-02.md"),
        r.0.join("daily/2022-11-06.md"),
    )
    .unwrap();
    let db = Connection::open(r.0.join(".kb/archive-v3.sqlite")).unwrap();
    db.execute_batch(
        "PRAGMA user_version=37; CREATE TABLE trace_controls(id TEXT, isolated INTEGER, paused INTEGER); CREATE TABLE trace_isolated(id TEXT);
        CREATE TABLE messages(id TEXT,at TEXT,role TEXT,kind TEXT,body TEXT);
        INSERT INTO messages VALUES ('past','2022-11-01T00:00:00','user','prompt','H3'),
            ('kept','2022-11-02T01:00:00','user','prompt','H3 H30 H3'),
            ('hidden','2022-11-02T02:00:00','assistant','final','H3'),
            ('progress','2022-11-02T03:00:00','assistant','progress','H3'),
            ('denied','2022-11-04T01:00:00','user','prompt','H3'),
            ('quote','2022-11-06T01:00:00','quote','quote','H3'),
            ('ok','2022-11-07T00:00:00','assistant','final','H3');",
    )
    .unwrap();
    let args = ["review", "--json", "--since", "2022-11-02", "--topic", "H3"];
    assert_eq!(
        r.json(&args)["log_days_matching"],
        json!([
            "2022-11-07 [archive] (1 mentions)",
            "2022-11-02 [archive] (2 mentions) · 2022-11-02.md (1 mentions)"
        ])
    );
    assert_eq!(
        r.json(&args[..4])["log_days_matching"],
        json!([
            "2022-11-07 [archive]",
            "2022-11-02 [archive] · 2022-11-02.md"
        ])
    );
    r.write("plug.yaml", "shape_version: 2\n");
    assert_eq!(
        r.json(&args)["log_days_matching"].as_array().unwrap().len(),
        3
    );
    for rule in ["archive-v3/**", ".kb/archive-v3.sqlite"] {
        r.write(
            "plug.yaml",
            &format!("shape_version: 2\nexclude: ['{rule}']\n"),
        );
        assert_eq!(r.json(&args)["log_days_matching"], json!([]));
    }
}

#[test]
fn marker_only_and_incomplete_windows_have_no_invented_rates_or_private_labels() {
    let marker = Repo::new("");
    marker.events(&["review_done"]);
    let r = marker.json(&["review", "--json"]);
    for metric in ["gate_block_pct", "zero_hit_pct", "quote_pass_pct"] {
        assert_eq!(r["observability"][metric], Value::Null);
    }
    assert!(marker.run(&["review"]).contains("Rates are unavailable"));

    let legacy = Repo::new("");
    legacy.events(&["PrivateEvent", "gate_deny", "zero_hit", "quote_reject"]);
    for args in [
        &["review", "--json"][..],
        &["review"],
        &["review", "--otel"],
    ] {
        let out = legacy.run(args);
        assert!(!out.contains("Private"), "{out}");
    }
    let r = legacy.json(&["review", "--json"]);
    assert_eq!(r["telemetry_counts"]["other"], 1);
    assert_eq!(r["observability"]["zero_hit_pct"], Value::Null);
    assert_eq!(r["observability"]["gate_block_pct"], 100.0);
    assert!(legacy.run(&["review"]).contains("1 zero-hit -,"));
}

#[test]
fn parallel_reminders_keep_tied_dates_stable_and_read_unindexed_changes() {
    let r = Repo::new("exclude: ['self/records/ignored.md']");
    let note = "---\nkind: note\ntool: none\nsituation: open\ndue: 2001-01-02\n---\n";
    r.write("self/records/b.md",note);
    r.write("self/records/a.md",note);
    r.write("self/records/ignored.md",note);
    r.run(&["index"]);
    let due = || r.json(&["status","--json"])["due_line"].as_str().unwrap().to_string();
    let serial = due();
    assert!(serial.contains("2 due") && serial.contains("a.md"), "{serial}");
    for i in 0..140 {
        r.write(&format!("self/records/filler-{i:03}.md"),
            &format!("---\nkind: note\ntool: none\nsituation: item {i}\n---\n"));
    }
    for _ in 0..3 { assert_eq!(due(), serial); }
    r.write("self/records/later.md", "---\nkind: note\ntool: none\nsupersedes: [a.md]\n---\n");
    let after = due();
    assert!(after.contains("1 due") && after.contains("b.md"), "{after}");
    r.write("self/records/b.md",&note.replace("due:","outcome: settled\ndue:"));
    assert!(r.json(&["status","--json"])["due_line"].is_null());
}

// Matching row counts alone do not establish content integrity.
#[test]
fn doctor_detects_same_row_edits_and_full_rebuild_restores_evidence() {
    let r=Repo::new("");
    r.write("self/records/pier.md","---\nkind: note\n---\n## Basis\norchard pier\n");
    r.run(&["index"]);
    for sql in [
        "UPDATE fts SET tokens='wrongword'",
        "UPDATE fts SET title_tokens='wrongtitle'",
        "UPDATE passage_text SET body='changedbody'",
        "UPDATE chunks SET excerpt='changedexcerpt'",
    ] {
        assert_eq!(check(&r.doctor(),"index_usability")["status"],"verified");
        let db=rusqlite::Connection::open(r.0.join(".kb/state.sqlite")).unwrap();
        assert!(db.execute(sql,[]).unwrap()>0);
        drop(db);
        r.run(&["index"]);
        let report=r.doctor();
        let state=check(&report,"index_usability");
        assert_eq!(state["status"],"failed");
        assert!(metric(state,"changed passages")>0);
        assert!(state["remediation"].as_str().unwrap().contains("--full"));
        assert!(!report.to_string().contains("wrongword"));
        r.run(&["index","--full"]);
    }
    assert_eq!(check(&r.doctor(),"index_usability")["status"],"verified");
}
