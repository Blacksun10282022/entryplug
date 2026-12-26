use super::{build_digest, parse_cutoff_day, records, render_text, telemetry_safe};
use crate::{
    config::{self, Config},
    store::{
        journal::Coverage,
        telemetry::{self, TelemetryEvent},
    },
};
use chrono::NaiveDate;
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

static TEST_CTR: AtomicUsize = AtomicUsize::new(0);

struct TempRepo {
    root: PathBuf,
}

impl TempRepo {
    fn new(tag: &str, extra_yaml: &str) -> Self {
        let id = TEST_CTR.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "ep3-review-unit-{}-{}-{}",
            tag,
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("self/records")).unwrap();
        fs::create_dir_all(root.join("self/memory")).unwrap();
        fs::create_dir_all(root.join("proposals/pending")).unwrap();
        fs::create_dir_all(root.join("tools/adr/dict")).unwrap();
        fs::create_dir_all(root.join("tools/adr/playbooks")).unwrap();
        fs::create_dir_all(root.join("tools/adr/materials")).unwrap();
        fs::create_dir_all(root.join("tools/adr/kit")).unwrap();
        let yaml = format!(
            "shape_version: 2\nlanguage: English\noutcome_days: 30\ntools:\n  - name: adr\n    path: tools/adr\n{}\n",
            extra_yaml
        );
        fs::write(root.join("plug.yaml"), yaml).unwrap();
        Self { root }
    }

    fn write(&self, rel: &str, content: &str) {
        let p = self.root.join(rel);
        if let Some(par) = p.parent() {
            fs::create_dir_all(par).unwrap();
        }
        fs::write(p, content).unwrap();
    }

    fn cfg(&self) -> Config {
        config::load(&self.root).unwrap()
    }

    fn path(&self) -> &Path {
        &self.root
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn day(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).unwrap()
}

fn mk_event(
    ts: &str,
    event: &str,
    detail: &str,
    pilot: &str,
    topic: &str,
    session_id: Option<&str>,
    rule: Option<&str>,
    latency_ms: Option<f64>,
    hits: Option<usize>,
) -> TelemetryEvent {
    TelemetryEvent {
        ts: ts.into(),
        event: event.into(),
        detail: detail.into(),
        pilot: pilot.into(),
        topic: topic.into(),
        session_id: session_id.map(String::from),
        rule: rule.map(String::from),
        latency_ms,
        hits,
    }
}

#[test]
fn explicit_due_notes_included_and_implicit_notes_never_nagged() {
    let repo = TempRepo::new(
        "due-notes",
        "  - name: no-default\n    path: tools/no-default\n    outcome_days: 0",
    );
    fs::create_dir_all(repo.path().join("tools/no-default")).unwrap();

    // 1. Explicit due note (past) -> MUST be included.
    repo.write(
        "self/records/2026-12-01-note-due.md",
        "---\nkind: note\nsituation: Check synthetic SLA memo\ndue: 2026-12-20\noutcome:\n---\n",
    );
    // 2. Auto-classified note (tool: none) with explicit due today and title only -> MUST be included.
    repo.write(
        "self/records/2026-12-05-note-title-only.md",
        "---\ntool: none\ntitle: Confirm rotation calendar\ndue: 2026-12-26\n---\n",
    );
    // 3. Old note without explicit due -> MUST NOT nag.
    repo.write(
        "self/records/2026-09-01-old-implicit-note.md",
        "---\nkind: note\nsituation: Scratch observation\n---\nJust a scratch note.\n",
    );
    // 4. Future explicit due note -> NOT due yet.
    repo.write(
        "self/records/2026-12-10-future-note.md",
        "---\nkind: note\nsituation: Q1 follow-up\ndue: 2027-01-15\n---\n",
    );
    // 5. Decision excluded from 30d default (outcome_days: 0) WITH explicit due -> MUST be included.
    repo.write(
        "self/records/2026-10-01-explicit-no-default.md",
        "---\ntool: no-default\nby: codex · test · 2026-10-01\nsituation: Explicit review gate\nverdict: Hold\ndue: 2026-12-10\noutcome:\n---\n",
    );
    // 6. Decision excluded from 30d default (outcome_days: 0) WITHOUT due -> NOT due.
    repo.write(
        "self/records/2026-09-01-implicit-no-default.md",
        "---\ntool: no-default\nby: codex · test · 2026-09-01\nsituation: Open experiment\nverdict: Keep testing\noutcome:\n---\n",
    );
    // 7. Standard decision >= 30d old without due -> implicit overdue.
    repo.write(
        "self/records/2026-11-01-implicit-decision.md",
        "---\ntool: adr\nby: codex · test · 2026-11-01\nsituation: Legacy queue split\nverdict: Stay on SQLite\noutcome:\n---\n",
    );
    // 8. Standard decision >= 30d old WITH future explicit due -> NOT due yet.
    repo.write(
        "self/records/2026-10-05-future-decision.md",
        "---\ntool: adr\nby: codex · test · 2026-10-05\nsituation: Annual contract\nverdict: Review next year\ndue: 2027-03-01\noutcome:\n---\n",
    );

    let cfg = repo.cfg();
    let digest = build_digest(
        &cfg,
        "2026-12-19".into(),
        day(2026, 12, 26),
        None,
        false,
        Coverage::default(),
        None,
        &[],
    );

    assert_eq!(digest.overdue_decisions.len(), 4, "{:?}", digest.overdue_decisions);
    assert!(digest.overdue_decisions[0].contains("2026-10-01-explicit-no-default.md (due 2026-12-10)"));
    assert!(digest.overdue_decisions[1].contains("2026-12-01-note-due.md (due 2026-12-20)"));
    assert!(digest.overdue_decisions[2].contains("2026-12-05-note-title-only.md (due 2026-12-26): Confirm rotation calendar"));
    assert!(digest.overdue_decisions[3].contains("2026-11-01-implicit-decision.md (no outcome since 2026-11-01)"));
    assert!(!digest.overdue_decisions.iter().any(|s| s.contains("old-implicit-note")));
    assert!(!digest.overdue_decisions.iter().any(|s| s.contains("future-note")));
    assert!(!digest.overdue_decisions.iter().any(|s| s.contains("implicit-no-default")));
    assert!(!digest.overdue_decisions.iter().any(|s| s.contains("future-decision")));

    assert_eq!(digest.evidence.explicit_due_active, 3);
    assert_eq!(digest.evidence.explicit_due_notes, 2);
    assert_eq!(digest.evidence.implicit_overdue_decisions, 1);
}

#[test]
fn topic_filter_runs_before_recent_limit_and_sets_accurate_total() {
    let repo = TempRepo::new("filter-before-limit", "");
    // 5 older matching records (Dec 20) + 125 newer non-matching records (Dec 25).
    for i in 0..5 {
        repo.write(
            &format!("self/records/2026-12-20-target-{:03}.md", i),
            &format!(
                "---\nkind: note\ntopic: alpha\nsituation: Target item {}\n---\n",
                i
            ),
        );
    }
    for i in 0..125 {
        repo.write(
            &format!("self/records/2026-12-25-noise-{:03}.md", i),
            &format!(
                "---\nkind: note\ntopic: noise\nsituation: Noise item {}\n---\n",
                i
            ),
        );
    }

    let cfg = repo.cfg();
    let filtered = build_digest(
        &cfg,
        "2026-12-01".into(),
        day(2026, 12, 26),
        Some("alpha"),
        false,
        Coverage::default(),
        None,
        &[],
    );
    assert_eq!(filtered.records_total, 5);
    assert_eq!(filtered.recent_records.len(), 5);
    assert!(filtered
        .recent_records
        .iter()
        .all(|r| r.file.contains("target-")));

    let all = build_digest(
        &cfg,
        "2026-12-01".into(),
        day(2026, 12, 26),
        None,
        false,
        Coverage::default(),
        None,
        &[],
    );
    assert_eq!(all.records_total, 130);
    assert_eq!(all.recent_records.len(), 120);
}

#[test]
fn superseded_records_and_amendments_resolve_cleanly() {
    let repo = TempRepo::new("sup-amend", "");

    // Chain: A1 -> superseded by A2 -> superseded by A3 (using list and stem formats).
    repo.write(
        "self/records/2026-10-01-chain-a1.md",
        "---\ntool: adr\nby: codex · test · 2026-10-01\nsituation: Pick storage\nverdict: Option A\ndue: 2026-11-01\ntopic: storage\n---\n",
    );
    repo.write(
        "self/records/2026-10-10-chain-a2.md",
        "---\ntool: adr\nby: codex · test · 2026-10-10\nsituation: Pick storage v2\nverdict: Option B\ndue: 2026-11-15\nsupersedes: 2026-10-01-chain-a1\ntopic: storage\n---\n",
    );
    repo.write(
        "self/records/2026-12-20-chain-a3.md",
        "---\ntool: adr\nby: codex · test · 2026-12-20\nsituation: Pick storage v3\nverdict: Option C\nchosen: agree\noutcome: it was right\nsupersedes:\n  - records/2026-10-10-chain-a2.md\ntopic: storage\n---\n",
    );

    // D1 amended with chosen + outcome via `extends:` -> settled, not overdue, not unresolved.
    repo.write(
        "self/records/2026-12-01-d1.md",
        "---\ntool: adr\nby: codex · test · 2026-12-01\nsituation: Queue policy\nverdict: Keep Postgres\ndue: 2026-12-10\ntopic: queue\n---\n",
    );
    repo.write(
        "self/records/2026-12-22-d1-amend.md",
        "---\nkind: note\nextends: 2026-12-01-d1\nsituation: Queue policy settled\nchosen: agree\noutcome: it was right\n---\n",
    );

    // D2 rescheduled to future via `amends:` -> neither D2 nor amendment overdue.
    repo.write(
        "self/records/2026-11-01-d2.md",
        "---\ntool: adr\nby: codex · test · 2026-11-01\nsituation: Cache TTL\nverdict: 5m TTL\nchosen: agree\ndue: 2026-12-01\ntopic: cache\n---\n",
    );
    repo.write(
        "self/records/2026-12-21-d2-defer.md",
        "---\nkind: note\namends: 2026-11-01-d2\nsituation: Defer cache review\ndue: 2027-02-01\n---\n",
    );

    // D3 rescheduled to another past due -> appears ONCE under new due date, no duplicate from amendment.
    repo.write(
        "self/records/2026-10-15-d3.md",
        "---\ntool: adr\nby: codex · test · 2026-10-15\nsituation: Alert budget\nverdict: Cap pages\nchosen: agree\ndue: 2026-11-01\ntopic: alerts\n---\n",
    );
    repo.write(
        "self/records/2026-11-20-d3-resched.md",
        "---\nkind: note\nextends: 2026-10-15-d3\nsituation: Move alert check\ndue: 2026-12-12\n---\n",
    );

    // D4 already settled, followed by an explicit-due follow-up note -> only follow-up note is due.
    repo.write(
        "self/records/2026-10-20-d4.md",
        "---\ntool: adr\nby: codex · test · 2026-10-20\nsituation: Vendor trial\nverdict: 30d pilot\nchosen: agree\noutcome: it was right\ntopic: vendor\n---\n",
    );
    repo.write(
        "self/records/2026-11-25-d4-followup.md",
        "---\nkind: note\nextends: 2026-10-20-d4\nsituation: Check renewal terms\ndue: 2026-12-18\n---\n",
    );

    // D5 has an amendment whose outcome was later superseded -> D5 becomes overdue again.
    repo.write(
        "self/records/2026-11-10-d5.md",
        "---\ntool: adr\nby: codex · test · 2026-11-10\nsituation: Backup drill\nverdict: Monthly restore\nchosen: agree\ndue: 2026-12-05\ntopic: backup\n---\n",
    );
    repo.write(
        "self/records/2026-12-06-d5-bad-amend.md",
        "---\nkind: note\nextends: 2026-11-10-d5\nsituation: Premature signoff\noutcome: done\n---\n",
    );
    repo.write(
        "self/records/2026-12-08-d5-retract.md",
        "---\nkind: note\nsupersedes: 2026-12-06-d5-bad-amend\nsituation: Retract premature signoff\n---\n",
    );

    // D6 amended by A6, then D6 superseded by S6 -> both D6 and A6 excluded!
    repo.write(
        "self/records/2026-10-02-d6.md",
        "---\ntool: adr\nby: codex · test · 2026-10-02\nsituation: Old rollout\nverdict: Manual\ndue: 2026-11-05\ntopic: rollout\n---\n",
    );
    repo.write(
        "self/records/2026-10-12-d6-amend.md",
        "---\nkind: note\nextends: 2026-10-02-d6\nsituation: Still pending\ndue: 2026-12-02\n---\n",
    );
    repo.write(
        "self/records/2026-12-23-d6-replace.md",
        "---\ntool: adr\nby: codex · test · 2026-12-23\nsituation: Automated rollout\nverdict: Automated\nchosen: agree\noutcome: it was right\nsupersedes: 2026-10-02-d6\ntopic: rollout\n---\n",
    );

    let cfg = repo.cfg();
    let digest = build_digest(
        &cfg,
        "2026-12-01".into(),
        day(2026, 12, 26),
        None,
        false,
        Coverage::default(),
        None,
        &[],
    );

    // Overdue must contain ONLY D5 (due 2026-12-05), D3 (due 2026-12-12), and D4 follow-up (due 2026-12-18).
    assert_eq!(digest.overdue_decisions.len(), 3, "{:?}", digest.overdue_decisions);
    assert!(digest.overdue_decisions[0].contains("2026-11-10-d5.md (due 2026-12-05)"));
    assert!(digest.overdue_decisions[1].contains("2026-10-15-d3.md (due 2026-12-12)"));
    assert!(digest.overdue_decisions[2].contains("2026-11-25-d4-followup.md (due 2026-12-18)"));

    // D1 recent digest reflects amended outcome and choice is resolved.
    let d1 = digest
        .recent_records
        .iter()
        .find(|r| r.file.ends_with("2026-12-01-d1.md"))
        .expect("d1 in recent_records");
    assert_eq!(d1.outcome, "it was right");
    assert_eq!(digest.evidence.unresolved_active_choices, 0);
    // Superseded: chain-a1, chain-a2, d5-bad-amend, d6, d6-amend => 5.
    assert_eq!(digest.evidence.superseded_records, 5);
    // Active amendments: d1-amend, d2-defer, d3-resched, d4-followup => 4.
    assert_eq!(digest.evidence.active_amendments, 4);

    // Amendment inherits parent topic `queue` when querying `--topic queue`.
    let q_digest = build_digest(
        &cfg,
        "2026-12-01".into(),
        day(2026, 12, 26),
        Some("queue"),
        false,
        Coverage::default(),
        None,
        &[],
    );
    assert!(q_digest
        .recent_records
        .iter()
        .any(|r| r.file.ends_with("2026-12-22-d1-amend.md")));
}

#[test]
fn topic_precision_rejects_substrings_paths_and_mismatched_explicit_topics() {
    let repo = TempRepo::new("topic-prec-review", "logs: logs");
    fs::create_dir_all(repo.path().join("logs")).unwrap();

    // Exact topic H3 overdue whose file & situation do NOT spell H3 -> MUST match --topic H3!
    repo.write(
        "self/records/2026-12-01-contract-check.md",
        "---\nkind: note\ntopic: H3\nsituation: Verify vendor SLA\ndue: 2026-12-15\n---\n",
    );
    // Distinct topics H30 and billing (verdict mentions H3 / auth) -> MUST NOT match H3 or auth!
    repo.write(
        "self/records/2026-12-20-h30-item.md",
        "---\nkind: note\ntopic: H30\nsituation: H30 sensor calibration\n---\n",
    );
    repo.write(
        "self/records/2026-12-21-billing.md",
        "---\ntool: adr\nby: codex · test · 2026-12-21\nsituation: Billing retries\nverdict: Unlike H3 and auth, retry 3 times\ntopic: billing\n---\n",
    );
    // Untagged records for boundary checks: email/wait (ai false positive), orchid-trail vs orchid-trailers.
    repo.write(
        "self/records/2026-12-22-daily-email.md",
        "---\nkind: note\nsituation: Maintain daily email wait queue\n---\n",
    );
    repo.write(
        "self/records/2026-12-22-ai-policy.md",
        "---\nkind: note\nsituation: Draft AI policy\n---\n",
    );
    repo.write(
        "self/records/2026-12-22-orchid-trail-east.md",
        "---\nkind: note\nsituation: East loop\n---\n",
    );
    repo.write(
        "self/records/2026-12-22-orchid-trailers.md",
        "---\nkind: note\nsituation: Trailer fleet\n---\n",
    );

    // Memory files: explicit topic mismatch + path-name trap ("review" is in temp dir name!).
    repo.write(
        "self/memory/billing-note.md",
        "---\nstatus: verified\ntopic: billing\n---\nDo not mix with H3 or auth.\n",
    );
    repo.write(
        "self/memory/mail-tips.md",
        "---\nstatus: verified\n---\nWait before sending email.\n",
    );

    // Trace log with CJK-adjacent H3 and false positive H30 / email.
    repo.write(
        "logs/2026-12-25.md",
        "Claude聊H3镜头\nH30 sensor log\nWait for email reply\n",
    );

    let cfg = repo.cfg();

    // 1. --topic H3 matches contract-check (including overdue!) and CJK log line, rejects H30 and billing.
    let h3 = build_digest(
        &cfg,
        "2026-12-01".into(),
        day(2026, 12, 26),
        Some("H3"),
        false,
        Coverage::default(),
        None,
        &[],
    );
    assert_eq!(h3.recent_records.len(), 1);
    assert!(h3.recent_records[0].file.ends_with("contract-check.md"));
    assert_eq!(h3.overdue_decisions.len(), 1);
    assert!(h3.overdue_decisions[0].contains("contract-check.md"));
    assert!(h3.memory_matches.is_empty());
    assert_eq!(h3.log_days_matching, vec!["2026-12-25.md (1 mentions)".to_string()]);

    // 2. --topic ai rejects email/wait/maintain/daily, matches ai-policy only.
    let ai = build_digest(
        &cfg,
        "2026-12-01".into(),
        day(2026, 12, 26),
        Some("ai"),
        false,
        Coverage::default(),
        None,
        &[],
    );
    assert_eq!(ai.recent_records.len(), 1);
    assert!(ai.recent_records[0].file.ends_with("ai-policy.md"));
    assert!(ai.memory_matches.is_empty());
    assert!(ai.log_days_matching.is_empty());

    // 3. --topic "Orchid Trail" matches orchid-trail-east, rejects orchid-trailers.
    let ot = build_digest(
        &cfg,
        "2026-12-01".into(),
        day(2026, 12, 26),
        Some("Orchid Trail"),
        false,
        Coverage::default(),
        None,
        &[],
    );
    assert_eq!(ot.recent_records.len(), 1);
    assert!(ot.recent_records[0].file.ends_with("orchid-trail-east.md"));

    // 4. --topic records and --topic review do NOT falsely match path prefixes or temp parent dirs.
    for noise in ["records", "self", "review"] {
        let res = build_digest(
            &cfg,
            "2026-12-01".into(),
            day(2026, 12, 26),
            Some(noise),
            false,
            Coverage::default(),
            None,
            &[],
        );
        assert!(res.recent_records.is_empty(), "false match for {}", noise);
        assert!(res.memory_matches.is_empty(), "memory false match for {}", noise);
    }

    // 5. TopicMatcher exact pulse matching rejects H30 and auth3.
    let tm = records::TopicMatcher::new("H3").unwrap();
    assert!(tm.matches_pulse("H3"));
    assert!(tm.matches_pulse("H3/camera"));
    assert!(!tm.matches_pulse("H30"));
    assert!(!tm.matches_pulse("SH3"));
    assert!(!tm.matches_pulse("H3-other"));
}

#[test]
fn machine_only_evidence_counts_choices_expirations_and_duplicates() {
    let repo = TempRepo::new("evidence", "");

    // Expired RULES section + review-due rule line.
    repo.write(
        "self/RULES.md",
        "model: test  reviewed: 2026-12-01\n\n## Current plan (expires 2026-11-30)\n- P1 · Keep scope small [2026-08]\n\n## Judgment rules\n- J1 · Check terms (review by 2026-10) [2026-08]\n",
    );
    // Expired material by expires:, expired material by default 90d TTL, kit file exempt from TTL.
    repo.write(
        "tools/adr/materials/2026-12-01-explicit-exp.md",
        "---\ndate: 2026-12-01\nexpires: 2026-12-10\n---\n",
    );
    repo.write(
        "tools/adr/materials/2026-08-01-ttl-exp.md",
        "---\ndate: 2026-08-01\n---\n",
    );
    repo.write(
        "tools/adr/kit/2025-01-01-static-kit.md",
        "---\ndate: 2025-01-01\n---\n",
    );
    // Duplicate + expired pending proposals.
    repo.write(
        "proposals/pending/2026-10-01-p1.md",
        "---\ntarget: self/RULES.md\nbase: new\nfrom: self/records/r1.md\n---\n",
    );
    repo.write(
        "proposals/pending/2026-12-20-p2.md",
        "---\ntarget: self/RULES.md\nbase: new\nfrom: self/records/r1.md\n---\n",
    );
    // Duplicate entry name/alias within same tool.
    repo.write(
        "tools/adr/dict/term-a.md",
        "---\nkind: concept\ntitle: Exit Cost\naliases:\n  - lock-in\n---\n",
    );
    repo.write(
        "tools/adr/dict/term-b.md",
        "---\nkind: concept\ntitle: Switching Cost\naliases:\n  - lock-in\n---\n",
    );
    // Duplicate active decisions (both unresolved choices).
    repo.write(
        "self/records/2026-12-20-dup-1.md",
        "---\ntool: adr\nby: codex · test · 2026-12-20\nsituation: Same vendor question\nverdict: Decline\n---\n",
    );
    repo.write(
        "self/records/2026-12-21-dup-2.md",
        "---\ntool: adr\nby: codex · test · 2026-12-21\nsituation: Same   vendor question\nverdict: Decline\n---\n",
    );

    let cfg = repo.cfg();
    let digest = build_digest(
        &cfg,
        "2026-12-01".into(),
        day(2026, 12, 26),
        None,
        false,
        Coverage::default(),
        None,
        &[],
    );
    let ev = &digest.evidence;
    assert_eq!(ev.unresolved_active_choices, 2);
    assert_eq!(ev.expired_rules, 1);
    assert_eq!(ev.rules_review_due, 1);
    assert_eq!(ev.expired_materials, 2);
    assert_eq!(ev.expired_proposals, 1);
    assert_eq!(ev.expirations_total, 4);
    assert_eq!(ev.duplicate_proposals, 1);
    assert_eq!(ev.duplicate_entry_names, 1);
    assert_eq!(ev.duplicate_active_records, 1);
    assert_eq!(ev.duplicates_total, 3);
}

#[test]
fn legacy_telemetry_never_leaks_raw_search_or_commands_in_review_or_otel() {
    let repo = TempRepo::new("tel-safe", "");
    let cfg = repo.cfg();

    let events = vec![
        mk_event(
            "2026-12-24T10:00:00",
            "search_call",
            "scope=tools q=PRIVATE_QUERY_ALPHA | SECRET_TERM_BETA",
            "",
            "adr",
            Some("sess-1"),
            Some("tools"),
            Some(4.5),
            Some(2),
        ),
        mk_event(
            "2026-12-24T10:01:00",
            "zero_hit",
            "scope=corpus q=PRIVATE_QUERY_GAMMA",
            "",
            "adr",
            Some("sess-1"),
            Some("corpus"),
            Some(3.0),
            Some(0),
        ),
        mk_event(
            "2026-12-24T10:02:00",
            "zero_hit",
            "RAW_LEGACY_QUERY_DELTA",
            "",
            "",
            Some("sess-1"),
            None,
            Some(2.0),
            Some(0),
        ),
        mk_event(
            "2026-12-24T10:03:00",
            "gate_deny",
            "sortie lock: Bash matched outbound rule — outward actions: curl -H 'X-Demo: DEMO_TOKEN_99' https://private.example.invalid/upload",
            "claude-code",
            "",
            Some("sess-1"),
            Some("sortie_lock"),
            Some(6.2),
            None,
        ),
        mk_event(
            "2026-12-24T10:04:00",
            "gate_deny",
            "berserk lock: shell command mutates protected path 'self/RULES.md' via CMD_PAYLOAD_OMEGA",
            "codex",
            "",
            Some("sess-2"),
            None,
            Some(5.1),
            None,
        ),
        mk_event(
            "2026-12-24T10:05:00",
            "gate_allow",
            "run_command: curl.exe https://local.example.invalid/SECRET_CMD_SIGMA",
            "antigravity",
            "",
            Some("sess-3"),
            Some("sortie_except"),
            Some(1.8),
            None,
        ),
        mk_event(
            "2026-12-24T10:06:00",
            "quote_reject",
            "entryplug quote verify (self/records/2026-12-24-bad.md): quote not found in 'SecretDoc':「PRIVATE_QUOTE_TEXT」",
            "claude-code",
            "adr",
            Some("sess-1"),
            Some("quote_verify"),
            Some(7.0),
            Some(1),
        ),
    ];

    let digest = build_digest(
        &cfg,
        "2026-12-19".into(),
        day(2026, 12, 26),
        None,
        true,
        Coverage::default(),
        None,
        &events,
    );
    let json_out = serde_json::to_string_pretty(&digest).unwrap();
    let text_out = render_text(&cfg, &digest, true);
    let safe_otel = telemetry_safe::sanitize_events_for_otel(&events);
    let otel_val = telemetry::export_otel_json(&safe_otel);
    let otel_out = serde_json::to_string_pretty(&otel_val).unwrap();

    let forbidden = [
        "PRIVATE_QUERY_ALPHA",
        "SECRET_TERM_BETA",
        "PRIVATE_QUERY_GAMMA",
        "RAW_LEGACY_QUERY_DELTA",
        "DEMO_TOKEN_99",
        "private.example.invalid",
        "CMD_PAYLOAD_OMEGA",
        "SECRET_CMD_SIGMA",
        "SecretDoc",
        "PRIVATE_QUOTE_TEXT",
        "curl",
    ];
    for needle in forbidden {
        assert!(!json_out.contains(needle), "json leaked {needle}: {json_out}");
        assert!(!text_out.contains(needle), "text leaked {needle}: {text_out}");
        assert!(!otel_out.contains(needle), "otel leaked {needle}: {otel_out}");
    }

    assert_eq!(digest.observability.gate_calls, 3);
    assert_eq!(digest.observability.gate_denies, 2);
    assert_eq!(digest.observability.by_rule.get("sortie_lock"), Some(&1));
    assert_eq!(digest.observability.by_rule.get("berserk_lock"), Some(&1));
    assert_eq!(digest.observability.sessions, 3);
    assert!(digest
        .top_zero_hits
        .iter()
        .any(|(k, n)| k == "scope=corpus tool=adr" && *n == 1));
    assert!(digest
        .top_zero_hits
        .iter()
        .any(|(k, n)| k == "scope=unknown" && *n == 1));
    assert!(digest
        .top_gate_denies
        .iter()
        .any(|(k, n)| k == "sortie_lock (claude-code)" && *n == 1));
    assert!(digest
        .top_gate_denies
        .iter()
        .any(|(k, n)| k == "berserk_lock (codex)" && *n == 1));
    assert_eq!(
        digest.quote_rejections,
        vec!["2026-12-24 · self/records/2026-12-24-bad.md · quote_not_found".to_string()]
    );

    let spans = otel_val["resourceSpans"][0]["scopeSpans"][0]["spans"]
        .as_array()
        .unwrap();
    assert_eq!(spans.len(), events.len());
    for sp in spans {
        let attrs = sp["attributes"].as_array().unwrap();
        assert!(
            !attrs.iter().any(|a| a["key"] == Value::String("entryplug.detail".into())),
            "entryplug.detail must not be emitted: {sp}"
        );
    }
}

#[test]
fn parse_cutoff_day_handles_days_weeks_iso_and_overflow() {
    let today = day(2026, 12, 26);
    assert_eq!(parse_cutoff_day("7d", today).as_deref(), Some("2026-12-19"));
    assert_eq!(parse_cutoff_day("2w", today).as_deref(), Some("2026-12-12"));
    assert_eq!(parse_cutoff_day("2026-12-01", today).as_deref(), Some("2026-12-01"));
    assert_eq!(parse_cutoff_day("999999999999999999w", today), None);
}
