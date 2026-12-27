//! All inputs are synthetic, including the records and their correction chains.
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static ID: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "rev-check-{}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_micros(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        for dir in [
            ".kb",
            "self/records",
            "self/memory",
            "tools/demo/materials",
            "tools/demo/kit",
        ] {
            fs::create_dir_all(path.join(dir)).unwrap();
        }
        fs::write(path.join("plug.yaml"),"shape_version: 2\ntools:\n  - name: demo\n    path: tools/demo\n    ttl_days: {default: 10}\n").unwrap();
        Self(path)
    }
    fn command(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_plug"))
            .current_dir(&self.0)
            .args(args)
            .env_remove("PLUG_ROOT")
            .env("PLUG_TRACE_SOURCES", "")
            .output()
            .unwrap()
    }
    fn call(&self, args: &[&str]) -> String {
        let out = self.command(args);
        assert!(out.status.success(), "{args:?} {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }
    fn read(&self) -> Value {
        serde_json::from_str(&self.call(&["review", "--json", "--since", "2000-01-01"])).unwrap()
    }
    fn write(&self, file: &str, fm: &str, text: &str) {
        fs::write(
            self.0.join(file),
            format!("---\n{fm}\n---\n## Topic\n{text}\n"),
        )
        .unwrap()
    }
    fn recheck(&self, expected: &str, query: &str) -> Value {
        let mut pack = json!({"context":"fixed","cases":[{"id":"a","query":query,"expect":expected,"review_on":"2999-01-01"}]});
        let check = |p: &Value| {
            fs::write(self.0.join("cases.json"), p.to_string()).unwrap();
            let out = self.command(&["review", "--recheck", "cases.json", "--context", "fixed"]);
            assert!(matches!(out.status.code(), Some(0 | 1)), "{out:?}");
            serde_json::from_slice::<Value>(&out.stdout).unwrap()["cases"][0].clone()
        };
        let first = check(&pack);
        assert!(first["evidence_sha256"].is_string(), "{first}");
        pack["cases"][0]["expect_sha256"] = first["evidence_sha256"].clone();
        check(&pack)
    }
    fn seed(&self) {
        self.call(&["index"]);
        Connection::open(self.0.join(".kb/state.sqlite")).unwrap().execute_batch(
            "INSERT INTO topic_pulse VALUES('Paper_Trail',8,2,'',''),('paper-trail/docs',2,6,'',''),('Paper-Trailers',6,9,'','');").unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn corrected_record_and_same_named_memory_have_separate_lifetimes() {
    let r = Fixture::new();
    let rec = "self/records/original.md";
    let mem = "self/memory/original.md";
    r.write(rec, "kind: note", "Coppergate");
    r.write(mem, "status: verified", "Silvergate");
    r.write(
        "self/records/follow.md",
        "kind: note\namends: '[[records/original.md|source]]'",
        "Revision",
    );
    r.call(&["index"]);
    assert_eq!(r.recheck(rec, "Coppergate")["evidence"], "review status");
    r.write(
        "self/records/follow.md",
        "kind: note\namends: original.md",
        "Revision",
    );
    r.call(&["index"]);
    assert_eq!(r.recheck(mem, "Silvergate")["action"], "keep");
    r.write(
        "self/records/cancel.md",
        "kind: note\nsupersedes: follow.md",
        "Withdraw correction",
    );
    r.call(&["index"]);
    assert_eq!(r.recheck(rec, "Coppergate")["action"], "keep");
}

#[test]
fn old_material_and_memory_are_not_reusable_as_verified_evidence() {
    let r = Fixture::new();
    let mat = "tools/demo/materials/brief.md";
    let kit = "tools/demo/kit/guide.md";
    r.write(mat, "date: 2001-01-01", "Bluegate");
    r.write(kit, "date: 2001-01-01", "Greengate");
    r.write(
        "self/memory/no.md",
        "status: verified\nexpires: 2001-01-01\ntopic: guides",
        "Magenta",
    );
    r.call(&["index"]);
    assert_eq!(r.recheck(mat, "Bluegate")["evidence"], "review status");
    assert_eq!(r.recheck(kit, "Greengate")["action"], "keep");
    let report = r.read();
    assert_eq!(report["evidence"]["expired_materials"], 1);
    assert_ne!(report["memory_counts"]["verified"], 1);
}

#[test]
fn topic_completion_resets_only_visible_matches_and_reports_the_global_date() {
    let r = Fixture::new();
    r.seed();
    let before = r.read();
    let report: Value = serde_json::from_str(&r.call(&[
        "review",
        "--topic",
        "Paper Trail",
        "--mark-reviewed",
        "--json",
    ]))
    .unwrap();
    assert_eq!(report["topic_pulses"].as_array().unwrap().len(), 2);
    let after = r.read();
    assert_eq!(after["last_review"], before["last_review"]);
    assert_eq!(report["last_review"], before["last_review"]);
    for p in after["topic_pulses"].as_array().unwrap() {
        let other = p["topic"] == "Paper-Trailers";
        assert_eq!(p["sessions_since"], if other { 6 } else { 0 });
        assert_eq!(p["fragments_since"], if other { 9 } else { 0 });
    }
    r.call(&["review", "--mark-reviewed"]);
    let done = r.read();
    assert!(done["last_review"].is_string());
    assert!(done["topic_pulses"]
        .as_array()
        .unwrap()
        .iter()
        .all(|p| p["sessions_since"] == 0));
}

#[test]
fn malformed_review_arguments_never_mark_a_global_review() {
    let r = Fixture::new();
    r.seed();
    let before = r.read();
    for tail in [
        &["--topic"][..],
        &["--topic", " "],
        &["--topic", "--json"],
        &["--since", "nonsense"],
        &["--since", "2025-02-31"],
        &["--topics", "Paper_Trail"],
    ] {
        let args = [&["review", "--mark-reviewed"][..], tail].concat();
        assert!(!r.command(&args).status.success(), "{args:?}");
        let after = r.read();
        assert_eq!(after["topic_pulses"], before["topic_pulses"]);
        assert_eq!(after["last_review"], before["last_review"]);
    }
}

#[test]
fn an_explicit_revision_does_not_spawn_a_second_implicit_decision() {
    let r = Fixture::new();
    r.write(
        "self/records/2001-01-01-policy.md",
        "tool: decide\ndue: 2001-01-02\nverdict: original",
        "Start",
    );
    r.write(
        "self/records/2001-01-03-first.md",
        "tool: decide\namends: 2001-01-01-policy\nverdict: latest\namended: 2001-01-05",
        "Correction",
    );
    r.write(
        "self/records/2001-01-04-second.md",
        "kind: note\namends: 2001-01-01-policy\nverdict: intermediate",
        "Interim",
    );
    r.write(
        "self/records/2001-01-06-more.md",
        "tool: decide\nextends: 2001-01-01-policy\nverdict: separate",
        "Extension",
    );
    let report = r.read();
    let policy = report["recent_records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["file"].as_str().unwrap().ends_with("-policy.md"))
        .unwrap();
    assert_eq!(policy["verdict"], "latest");
    assert_eq!(report["evidence"]["unresolved_active_choices"], 2);
    assert_eq!(report["overdue_decisions"].as_array().unwrap().len(), 2);
}

#[test]
fn failed_pulse_reset_rolls_back_and_never_marks_a_global_review() {
    let r = Fixture::new();
    r.seed();
    let before = r.read();
    let db = Connection::open(r.0.join(".kb/state.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER block_one BEFORE UPDATE ON topic_pulse WHEN OLD.topic='paper-trail/docs'
        BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END;",
    )
    .unwrap();
    for tail in [&["--topic", "Paper Trail"][..], &[]] {
        assert!(!r
            .command(&[&["review", "--mark-reviewed"][..], tail].concat())
            .status
            .success());
        let after = r.read();
        assert_eq!(after["last_review"], before["last_review"]);
        assert_eq!(after["topic_pulses"], before["topic_pulses"]);
    }
}

#[test]
fn a_same_day_follow_up_to_a_revision_wins_even_when_its_filename_sorts_first() {
    let r = Fixture::new();
    r.write(
        "self/records/2001-01-01-base.md",
        "tool: decide\nverdict: first\ndue: 2001-02-03",
        "Decision",
    );
    r.write(
        "self/records/2001-01-02-z.md",
        "kind: note\namends: 2001-01-01-base\nverdict: second\ndue: 2001-03-04",
        "First revision",
    );
    r.write(
        "self/records/2001-01-02-a.md",
        "kind: note\namends: 2001-01-02-z\nverdict: third\ndue: 2999-03-04",
        "Second revision",
    );
    let report = r.read();
    let base = report["recent_records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["file"].as_str().unwrap().ends_with("-base.md"))
        .unwrap();
    assert_eq!(base["verdict"], "third");
    assert_eq!(report["overdue_decisions"], json!([]));
}
