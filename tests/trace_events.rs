use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

const TS: &str = "2026-12-09T05:55:00.000Z";
struct Sandbox {
    home: PathBuf,
    root: PathBuf,
}
impl Sandbox {
    fn new(case: &str) -> Self {
        let home = std::env::temp_dir().join(format!(
            "events-{case}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let root = home.join("demo-app");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("plug.yaml"), "shape_version: 2\n").unwrap();
        Self { home, root }
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_plug"));
        cmd.arg("--root")
            .arg(&self.root)
            .args(args)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("CLAUDE_CONFIG_DIR", self.home.join(".claude"))
            .env("CODEX_HOME", self.home.join(".codex"))
            .env_remove("PLUG_ROOT")
            .env_remove("PLUG_TRACE_SOURCES");
        cmd
    }
    fn run(&self, args: &[&str]) -> String {
        let result = self.command(args).output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    }
    fn sync(&self) -> String {
        self.run(&["trace", "sync"])
    }
    fn db(&self) -> Connection {
        Connection::open(self.root.join(".kb/archive-v3.sqlite")).unwrap()
    }
    fn turns(&self) -> Value {
        serde_json::from_str::<Value>(&self.run(&["catchup", "--json", "--full", "-k", "40"]))
            .unwrap()["turns"]
            .clone()
    }
    fn rollout(&self) -> PathBuf {
        let path = self.home.join(".codex/sessions/events.jsonl");
        append(
            &path,
            &[json!({"type":"session_meta","payload":{"id":"r","cwd":self.root}})],
        );
        path
    }
    fn claude(&self, name: &str) -> PathBuf {
        let slug = self.root.to_string_lossy().replace(['\\', '/', ':'], "-");
        self.home
            .join(".claude/projects")
            .join(slug)
            .join(format!("{name}.jsonl"))
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.home);
    }
}
fn append(p: &Path, rows: &[Value]) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(p)
        .unwrap();
    for row in rows {
        writeln!(f, "{row}").unwrap();
    }
}
fn event(kind: &str, msg: &str) -> Value {
    json!({"timestamp":TS,"type":"event_msg","payload":{"type":kind,"message":msg}})
}
fn start(turn: &str) -> Value {
    json!({"timestamp":TS,"type":"event_msg","payload":{"type":"task_started","turn_id":turn}})
}
fn response(id: &str, role: &str, body: &str) -> Value {
    json!({"timestamp":TS,"type":"response_item","payload":{"id":id,"type":"message","role":role,
        "phase":"final_answer","content":[{"type":"text","text":body}]}})
}
fn count(s: &Sandbox, query: &str) -> usize {
    s.db().query_row(query, [], |r| r.get(0)).unwrap()
}

#[test]
fn event_first_promotes_final_and_normalizes_wrappers_across_processes() {
    let s = Sandbox::new("mirrors");
    let f = s.rollout();
    append(&f, &[start("first"), event("user_message", "hello")]);
    s.sync();
    let first = s.turns()[0]["message"]["id"].clone();
    append(
        &f,
        &[
            response(
                "q",
                "user",
                "# Context from my IDE setup:\nextra\n## My request for Codex:\nhello",
            ),
            event("agent_message", "first reply"),
        ],
    );
    s.sync();
    let pre = s.turns();
    assert_eq!(pre.as_array().unwrap().len(), 1);
    assert_eq!(pre[0]["message"]["id"], first);
    append(
        &f,
        &[
            response("a", "assistant", "first reply"),
            event("task_complete", ""),
        ],
    );
    s.sync();
    let turns = s.turns();
    assert_eq!(turns[0]["reply_status"], "complete");
    assert_eq!(turns[0]["reply"]["text"], "first reply");
    assert_eq!(turns[0]["reply"]["parent_id"], first);
    assert_eq!(count(&s, "SELECT count(*) FROM messages"), 2);
    assert!(s.sync().contains("0 turns"));
    let reset = s.db();
    reset.execute("DELETE FROM trace_sources", []).unwrap();
    drop(reset);
    s.sync();
    assert_eq!(s.turns(), turns);
}
#[test]
fn same_body_same_millisecond_preserves_independent_messages_and_turns() {
    let s = Sandbox::new("duplicates");
    let f = s.rollout();
    append(
        &f,
        &[
            start("first"),
            response("a", "user", "again"),
            event("user_message", "again"),
            response("b", "user", "again"),
            event("user_message", "again"),
            event("user_message", "again"),
            json!({"type":"turn_context","payload":{"turn_id":"second"}}),
            response("c", "user", "again"),
            response("d", "user", "again"),
            response("e", "user", "again"),
        ],
    );
    s.sync();
    assert_eq!(
        count(&s, "SELECT count(*) FROM messages WHERE role='user'"),
        6
    );
    assert_eq!(
        count(&s, "SELECT count(*) FROM messages WHERE turn_id='second'"),
        3
    );
}
#[test]
fn automation_metadata_and_multiblock_input_do_not_capture_the_next_owner() {
    let s = Sandbox::new("blocks");
    let f = s.rollout();
    let mut job = response("timer", "user", "audit");
    job["payload"]["automated"] = json!(true);
    let mut owner = response("b", "user", "unwrapped");
    owner["payload"]["content"] = json!([
        {"type":"input_text","text":"<environment_context>hidden</environment_context>"},
        {"type":"input_text","text":"real prompt"},{"type":"input_text","text":"second paragraph"},
        {"type":"input_text","text":"<system-reminder>hidden</system-reminder>"}]);
    append(&f, &[start("timer"), event("user_message", "audit")]);
    s.sync();
    append(
        &f,
        &[
            job,
            response("auto", "assistant", "robot"),
            start("owner"),
            owner,
            response("ans", "assistant", "visible"),
        ],
    );
    s.sync();
    let turns = s.turns();
    assert_eq!(turns.as_array().unwrap().len(), 1);
    assert_eq!(turns[0]["message"]["text"], "real prompt\nsecond paragraph");
    assert_eq!(turns[0]["reply"]["text"], "visible");
    assert_eq!(
        count(&s, "SELECT count(*) FROM messages WHERE kind='automation'"),
        2
    );
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM messages WHERE body LIKE '%hidden%'"
        ),
        0
    );
}
#[test]
fn slug_collision_and_workspace_change_fail_closed_even_after_append() {
    let s = Sandbox::new("scope");
    let other = s.home.join("demo_app");
    let reply = |id| json!({"type":"assistant","timestamp":TS,"uuid":id,"message":{"stop_reason":"end_turn","content":"foreign"}});
    let wrong = json!({"type":"user","timestamp":TS,"cwd":other,"message":{"content":"foreign"}});
    append(
        &s.claude("wrong"),
        &[reply("before"), wrong.clone(), reply("after")],
    );
    let f = s.claude("mixed");
    append(
        &f,
        &[
            json!({"type":"queue-operation"}),
            reply("unscoped"),
            json!({"type":"user","timestamp":TS,"cwd":s.root,"uuid":"u","message":{"content":[
            {"type":"text","text":"<system-reminder>not owner</system-reminder>"},
            {"type":"text","text":"owner"},{"type":"text","text":"<environment_context>hidden</environment_context>"}]}}),
        ],
    );
    s.sync();
    append(
        &f,
        &[
            json!({"type":"assistant","uuid":"a","timestamp":TS,"message":{"stop_reason":"end_turn","content":"trusted"}}),
        ],
    );
    s.sync();
    append(&f, &[wrong, reply("other")]);
    s.sync();
    append(&f, &[reply("after-restart")]);
    s.sync();
    assert_eq!(count(&s, "SELECT count(*) FROM messages"), 2);
    assert_eq!(s.turns()[0]["message"]["text"], "owner");
    assert_eq!(s.turns()[0]["reply"]["text"], "trusted");
}
#[test]
fn interrupted_progress_has_a_status_without_a_fabricated_final() {
    let s = Sandbox::new("aborted");
    let f = s.rollout();
    let mut progress = response("p", "assistant", "intermediate");
    progress["payload"]["phase"] = json!("commentary");
    append(&f, &[start("a"), response("u", "user", "first"), progress]);
    s.sync();
    let before = s.turns();
    assert_eq!(before[0]["reply_status"], "partial");
    assert!(before[0]["reply"].is_null());
    append(
        &f,
        &[
            event("turn_aborted", ""),
            start("b"),
            response("u2", "user", "next"),
            event("agent_message", "unclassified"),
            event("turn_aborted", ""),
        ],
    );
    s.sync();
    for turn in s.turns().as_array().unwrap() {
        assert_eq!(turn["reply_status"], "interrupted");
        assert!(turn["reply"].is_null());
    }
    assert!(s.run(&["catchup"]).contains("interrupted"));
    let ag = s
        .home
        .join(".gemini/antigravity/brain/c/.system_generated/logs/transcript_full.jsonl");
    append(
        &ag,
        &[
            json!({"type":"USER_INPUT","cwd":s.root,"created_at":TS,"content":"agency"}),
            json!({"type":"PLANNER_RESPONSE","created_at":TS,"status":"CANCELLED","content":"cancelled text"}),
        ],
    );
    s.sync();
    let turns = s.turns();
    let a = turns
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["message"]["pilot"] == "antigravity")
        .unwrap();
    assert_eq!(a["reply_status"], "interrupted");
    assert!(a["reply"].is_null());
}
#[test]
fn late_stop_is_attributed_to_the_right_turn_even_without_assistant_text() {
    let s = Sandbox::new("late-stop");
    let f = s.rollout();
    append(
        &f,
        &[
            start("a"),
            response("one", "user", "first"),
            start("b"),
            response("two", "user", "second"),
            event("agent_message", "second reply"),
        ],
    );
    s.sync();
    append(
        &f,
        &[
            json!({"type":"event_msg","timestamp":TS,"payload":{"type":"turn_aborted","turn_id":"a"}}),
            response("ans", "assistant", "second reply"),
            event("task_complete", ""),
        ],
    );
    s.sync();
    let rows = s.turns();
    assert_eq!(rows[0]["reply_status"], "complete");
    assert_eq!(rows[1]["reply_status"], "interrupted");
    assert!(rows[1]["reply"].is_null());
    assert_eq!(count(&s, "SELECT count(*) FROM messages"), 3);
}

fn history(s: &Sandbox) -> Connection {
    let folder = s.home.join(".codex");
    fs::create_dir_all(&folder).unwrap();
    let state = Connection::open(folder.join("state_5.sqlite")).unwrap();
    state
        .execute_batch("CREATE TABLE threads(id TEXT,rollout_path TEXT,cwd TEXT,source TEXT)")
        .unwrap();
    state
        .execute(
            "INSERT INTO threads VALUES('r','absent.jsonl',?,'vscode')",
            [s.root.to_str()],
        )
        .unwrap();
    let db = Connection::open(folder.join("thread_history_1.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE thread_turns(thread_id TEXT,turn_id TEXT,status TEXT);
        INSERT INTO thread_turns VALUES('r','a','inProgress');
        CREATE TABLE thread_items(thread_id TEXT,item_json TEXT,turn_id TEXT,rollout_ordinal INTEGER,created_at_ms INTEGER,item_id TEXT,item_type TEXT);
        CREATE TABLE thread_history_projection_state(thread_id TEXT,next_rollout_ordinal INTEGER,next_rollout_byte_offset INTEGER,items_revision INTEGER,items_revision_byte_offset INTEGER);
        INSERT INTO thread_history_projection_state VALUES('r',4,200,3,200)").unwrap();
    db
}

#[test]
fn projected_status_updates_without_changing_projection_offsets_or_duplicating_rows() {
    let s = Sandbox::new("database");
    let db = history(&s);
    for (i, p) in [
        json!({"type":"userMessage","text":"same"}),
        json!({"type":"userMessage","text":"same"}),
        json!({"type":"agentMessage","phase":"finalAnswer","text":"draft"}),
    ]
    .into_iter()
    .enumerate()
    {
        db.execute(
            "INSERT INTO thread_items VALUES('r',?,'a',?,1780000000000,?,?)",
            params![p.to_string(), i, i.to_string(), p["type"].as_str()],
        )
        .unwrap();
    }
    for (state, expected) in [
        ("inProgress", "partial"),
        ("completed", "complete"),
        ("interrupted", "interrupted"),
    ] {
        db.execute("UPDATE thread_turns SET status=?", [state])
            .unwrap();
        s.sync();
        assert_eq!(s.turns()[0]["reply_status"], expected);
        assert!(s.sync().contains("0 turns"));
        assert_eq!(count(&s, "SELECT count(*) FROM messages"), 3);
    }
    // A rollout projected later has different IDs for the same two user messages.
    let f = s.rollout();
    append(
        &f,
        &[
            start("a"),
            response("native-a", "user", "same"),
            response("native-b", "user", "same"),
            response("native-c", "user", "same"),
        ],
    );
    s.sync();
    s.sync();
    assert_eq!(
        count(&s, "SELECT count(*) FROM messages WHERE role='user'"),
        3
    );
}

fn agy_files(s: &Sandbox, id: &str, root: &Path) -> PathBuf {
    let path = s
        .home
        .join(".gemini/antigravity/brain")
        .join(id)
        .join(".system_generated/logs/transcript_full.jsonl");
    append(
        &path,
        &[
            json!({"type":"USER_INPUT","created_at":TS,"step_index":0,"cwd":root,"content":id}),
            json!({"type":"PLANNER_RESPONSE","created_at":TS,"step_index":1,"status":"DONE","content":format!("answer {id}")}),
        ],
    );
    path
}

#[test]
fn unmapped_antigravity_ids_survive_late_catalog_and_same_step_numbers() {
    let s = Sandbox::new("agy-fallback");
    agy_files(&s, "alpha", &s.root);
    let beta = agy_files(&s, "beta", &s.root);
    agy_files(&s, "unrelated", &s.home);
    let child = s
        .home
        .join(".gemini/antigravity/brain/child/.system_generated/logs/transcript.jsonl");
    append(
        &child,
        &[json!({"type":"USER_INPUT","created_at":TS,"step_index":0,
        "cwd":s.root,"parent_conversation_id":"alpha","content":"other agent"})],
    );
    let no_metadata = s
        .home
        .join(".gemini/antigravity-cli/brain/unverified/.system_generated/logs/transcript.jsonl");
    append(
        &no_metadata,
        &[json!({"type":"USER_INPUT","created_at":TS,"step_index":0,"content":"not scoped"})],
    );
    s.sync();
    let initial = s.turns();
    assert_eq!(initial.as_array().unwrap().len(), 2);
    for t in initial.as_array().unwrap() {
        let id = t["message"]["text"].as_str().unwrap();
        assert_eq!(t["message"]["session"], id);
        assert_eq!(t["reply"]["text"], format!("answer {id}"));
        assert!(t["preceding_context"].is_null());
    }
    let db =
        Connection::open(s.home.join(".gemini/antigravity/conversation_summaries.db")).unwrap();
    db.execute_batch("CREATE TABLE conversation_summaries(conversation_id TEXT,workspace_uris TEXT); BEGIN EXCLUSIVE").unwrap();
    s.sync();
    assert_eq!(s.turns(), initial);
    db.execute_batch("COMMIT").unwrap();
    for id in ["alpha", "beta"] {
        db.execute(
            "INSERT INTO conversation_summaries VALUES(?,?)",
            params![id, json!([s.root]).to_string()],
        )
        .unwrap();
    }
    append(
        &beta,
        &[json!({"type":"USER_INPUT","created_at":TS,"step_index":2,"content":"again"})],
    );
    s.sync();
    let t = s.turns();
    assert_eq!(t[0]["message"]["session"], "beta");
    assert_eq!(t[0]["preceding_context"]["text"], "answer beta");
    assert_eq!(count(&s, "SELECT COUNT(*) FROM messages"), 5);
    assert!(s.sync().contains("0 turns"));
}

#[test]
fn ambiguous_pre_release_cursor_is_not_silently_reused() {
    let s = Sandbox::new("agy-old");
    agy_files(&s, "alpha", &s.root);
    s.sync();
    s.db()
        .execute(
            "UPDATE trace_sources SET cursor=json_set(cursor,'$.session','transcript_full')",
            [],
        )
        .unwrap();
    let before = s.turns();
    let output = s.command(&["trace", "sync"]).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("backfill"));
    assert_eq!(before, s.turns());
}

fn wrapped(body: &str) -> String {
    format!("# Context from my IDE setup:\nignored\n## My request for Codex:\n# Files mentioned by the user:\nignored\n## My request:\n{body}")
}

#[test]
fn ide_wrappers_run_the_same_classification_as_their_unwrapped_mirrors() {
    let s = Sandbox::new("ide");
    let f = s.rollout();
    let cases=[
        ("[scheduled check] inspect logs",false),
        ("<automation>relay</automation>",false),
        ("automated only in metadata",true),
        ("also automated only in metadata",true),
        ("<system-reminder>internal</system-reminder>",false),
        ("> quoted option\nI choose B",false),
        ("<send_user_message_question_reply>[{\"question\":\"which?\",\"answer\":\"third\"}]</send_user_message_question_reply>",false),
        ("<realtime_delegation><transcript_delta>user: voice\nassistant: playback</transcript_delta></realtime_delegation>",false),
        ("normal request",false)
    ];
    for (i, (text, automated)) in cases.iter().enumerate() {
        let mut e = event("user_message", text);
        e["payload"]["automated"] = json!(automated);
        let r = response(&format!("q{i}"), "user", &wrapped(text));
        let (first, second) = if i % 2 == 0 { (e, r) } else { (r, e) };
        append(&f, &[start(&format!("t{i}")), first]);
        s.sync();
        append(&f, &[second]);
        if i < 4 {
            append(
                &f,
                &[response(&format!("a{i}"), "assistant", "machine reply")],
            );
        }
    }
    s.sync();
    assert_eq!(
        count(&s, "SELECT count(*) FROM messages WHERE role='automation'"),
        4
    );
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM messages WHERE role='assistant' AND kind='automation'"
        ),
        4
    );
    assert_eq!(
        count(&s, "SELECT count(*) FROM messages WHERE role='quote'"),
        2
    );
    assert_eq!(count(&s,"SELECT count(*) FROM messages WHERE role='user' AND body IN ('I choose B','third','voice','normal request')"),4);
    assert_eq!(
        count(
            &s,
            "SELECT count(*) FROM messages WHERE role='assistant' AND body='playback'"
        ),
        1
    );
    assert_eq!(count(&s, "SELECT count(*) FROM messages"), 15);
    assert!(s.sync().contains("0 turns"));
}

#[test]
fn incomplete_final_waits_for_the_terminal_record_even_across_processes() {
    let s = Sandbox::new("incomplete");
    let path = s.rollout();
    append(
        &path,
        &[
            start("a"),
            response("u", "user", "question"),
            response("r", "assistant", "draft"),
        ],
    );
    let abort = event("turn_aborted", "").to_string();
    let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
    write!(f, "{}", &abort[..19]).unwrap();
    s.sync();
    let t = s.turns();
    assert_eq!(t[0]["reply_status"], "unknown");
    assert_eq!(t[0]["reply"]["text"], "draft");
    writeln!(f, "{}", &abort[19..]).unwrap();
    s.sync();
    assert_eq!(s.turns()[0]["reply_status"], "interrupted");
}

#[test]
fn terminal_event_status_is_stricter_than_its_name() {
    let s = Sandbox::new("terminal");
    let path = s.rollout();
    let cases = [
        ("incomplete", "partial"),
        ("inProgress", "partial"),
        ("max_tokens", "partial"),
        ("FAILED", "interrupted"),
        ("ABORTED", "interrupted"),
        ("INTERRUPTED", "interrupted"),
        ("unrecognized", "unknown"),
        ("completed", "complete"),
        ("", "complete"),
    ];
    for (i, (state, _)) in cases.iter().enumerate() {
        let kind = if i % 2 == 0 {
            "turn_completed"
        } else {
            "task_complete"
        };
        append(
            &path,
            &[
                start(&format!("t{i}")),
                response(&format!("q{i}"), "user", &format!("ask{i}")),
                response(&format!("a{i}"), "assistant", "reply"),
                json!({"type":"event_msg","timestamp":TS,"payload":{"type":kind,"status":state}}),
            ],
        );
    }
    s.sync();
    let turns = s.turns();
    for (i, (state, expected)) in cases.iter().rev().enumerate() {
        assert_eq!(turns[i]["reply_status"], *expected, "{state}");
    }
}

#[test]
fn sqlite_fallback_interrupts_an_existing_rollout_even_when_only_prompt_is_projected() {
    let s = Sandbox::new("history-stop");
    let path = s.rollout();
    append(
        &path,
        &[
            start("a"),
            response("q", "user", "question"),
            response("r", "assistant", "draft"),
            event("task_complete", ""),
        ],
    );
    s.sync();
    assert_eq!(s.turns()[0]["reply_status"], "complete");
    fs::rename(&path, path.with_extension("moved")).unwrap();
    let db = history(&s);
    db.execute_batch(r#"UPDATE thread_turns SET status='interrupted';
        INSERT INTO thread_items VALUES('r','{"type":"userMessage","text":"question"}','a',0,1780000000000,'new-q','userMessage')"#).unwrap();
    s.sync();
    assert_eq!(s.turns()[0]["reply_status"], "interrupted");
    assert_eq!(count(&s,"SELECT count(*) FROM messages WHERE role='assistant' AND status='interrupted' AND source LIKE 'events.jsonl#%'"),1);
    db.execute_batch(r#"INSERT INTO thread_items VALUES('r','{"type":"agentMessage","phase":"finalAnswer","text":"draft"}','a',1,1780000000000,'new-r','agentMessage');
        UPDATE thread_history_projection_state SET items_revision=4"#).unwrap();
    s.sync();
    assert_eq!(count(&s, "SELECT count(*) FROM messages"), 2);
    assert_eq!(s.turns()[0]["reply"]["status"], "interrupted");
}

#[test]
fn null_or_missing_projection_status_preserves_item_evidence() {
    let s = Sandbox::new("item-status");
    let db = history(&s);
    db.execute_batch(r#"UPDATE thread_turns SET status=NULL;
        INSERT INTO thread_items VALUES('r','{"type":"userMessage","text":"one"}','a',0,1780000000000,'q1','userMessage'),
         ('r','{"type":"agentMessage","phase":"finalAnswer","text":"reply","status":"failed"}','a',1,1780000000000,'a1','agentMessage'),
         ('r','{"type":"userMessage","text":"two"}','b',2,1780000000000,'q2','userMessage'),
         ('r','{"type":"agentMessage","phase":"finalAnswer","text":"reply","status":"completed"}','b',3,1780000000000,'a2','agentMessage'),
         ('r','{"type":"userMessage","text":"three"}','c',4,1780000000000,'q3','userMessage'),
         ('r','{"type":"agentMessage","phase":"finalAnswer","text":"reply"}','c',5,1780000000000,'a3','agentMessage')"#).unwrap();
    s.sync();
    let t = s.turns();
    assert_eq!(t[2]["reply_status"], "interrupted");
    assert_eq!(t[1]["reply_status"], "complete");
    assert_eq!(t[0]["reply_status"], "unknown");
}

#[test]
fn failed_item_revises_rollout_even_if_the_turn_row_is_missing() {
    let s = Sandbox::new("history-failed-item");
    let path = s.rollout();
    append(
        &path,
        &[
            start("a"),
            response("q", "user", "question"),
            response("r", "assistant", "draft"),
            event("task_complete", ""),
        ],
    );
    s.sync();
    fs::rename(&path, path.with_extension("moved")).unwrap();
    let db = history(&s);
    db.execute_batch(r#"DELETE FROM thread_turns;
        INSERT INTO thread_items VALUES('r','{"type":"userMessage","text":"question"}','a',0,1780000000000,'new-q','userMessage'),
        ('r','{"type":"agentMessage","phase":"finalAnswer","text":"draft","status":"FAILED"}','a',1,1780000000000,'new-r','agentMessage')"#).unwrap();
    s.sync();
    assert_eq!(count(&s, "SELECT count(*) FROM messages"), 2);
    assert_eq!(s.turns()[0]["reply_status"], "interrupted");
    assert_eq!(s.turns()[0]["reply"]["status"], "interrupted");
}

#[test]
fn claude_mixed_workspaces_resume_at_proven_rows_and_keep_coverage() {
    let s = Sandbox::new("claude-return");
    let path = s.claude("mixed");
    let user = |id:&str, cwd:&Path| json!({"type":"user","sessionId":"mixed","uuid":id,"timestamp":TS,
        "cwd":cwd,"message":{"content":id}});
    let assistant = |id:&str| json!({"type":"assistant","sessionId":"mixed","uuid":id,"timestamp":TS,
        "message":{"content":id,"stop_reason":"end_turn"}});
    let other = s.home.join("demo_app"); // The native slug for this sibling collides.
    let report = || {
        let text = fs::read_to_string(s.root.join(".kb/trace-health.json")).unwrap();
        serde_json::from_str::<Value>(&text).unwrap()["pilots"][0].clone()
    };
    append(&path,&[
        user("before",&s.root),user("foreign",&s.root.join("nested-project")),assistant("foreign-reply"),
        user("returned",&s.root),assistant("back"),user("foreign-again",&other),
    ]);
    s.sync();
    assert_eq!(count(&s,"SELECT count(*) FROM messages"),3);
    assert_eq!(report()["checked_messages"],3);
    assert_eq!(report()["verified"],true);
    assert_eq!(count(&s,"SELECT count(*) FROM trace_sources"),1);
    append(&path,&[assistant("foreign-after-reopen")]);
    s.sync();
    let mut explicit = assistant("new-answer");
    explicit["cwd"]=json!(s.root);
    append(&path,&[explicit, user("last",&s.root), assistant("answer")]);
    s.sync();
    s.sync();
    assert_eq!(count(&s,"SELECT count(*) FROM messages WHERE body LIKE 'foreign%'"),0);
    // An explicit stop can be preserved without inventing an owner or a
    // verified automated source. Direct ID lookup remains available.
    let orphan:String=s.db().query_row("SELECT id FROM messages WHERE body='new-answer'
        AND parent_id='' AND kind='unattributed' AND status='complete'",[],|r|r.get(0)).unwrap();
    let direct:Value=serde_json::from_str(&s.run(&["catchup","--id",&orphan,"--json","--full"])).unwrap();
    assert_eq!(direct["turns"][0]["message"]["text"], "new-answer");
    assert_eq!(direct["turns"][0]["message"]["role"], "assistant");
    s.run(&["index"]);
    let logs:Value=serde_json::from_str(&s.run(&["search","answer","--scope","logs","--json"])).unwrap();
    assert_eq!(logs["rows"].as_array().unwrap().len(),1);
    assert!(!logs.to_string().contains(&orphan));
    assert_eq!(count(&s,"SELECT count(*) FROM messages"),6);
    assert_eq!(report()["checked_messages"],6);
    assert_eq!(report()["verified"],true);
    let turns=s.turns();
    assert_eq!(turns[0]["reply"]["text"],"answer");
    assert_eq!(turns[1]["reply"]["text"],"back");
    assert_eq!(turns[2]["reply_status"],"unknown");
    assert!(turns[2]["reply"].is_null());
}

#[test]
fn claude_requires_fresh_workspace_evidence_after_a_foreign_prefix_or_session_change() {
    let s = Sandbox::new("claude-evidence");
    let path = s.claude("switches");
    let row = |id:&str,session:&str|json!({"type":"user","timestamp":TS,"sessionId":session,
        "uuid":id,"message":{"content":id}});
    let mut first=row("foreign-first","switches");
    first["cwd"]=json!(s.home.join("demo_app"));
    let mut here=row("here","switches");
    here["cwd"]=json!(s.root);
    let mut second=row("here-again","another");
    second["cwd"]=json!(s.root);
    append(&path,&[first,row("foreign-no-project","switches"),here,row("foreign-state","another")]);
    s.sync();
    append(&path,&[row("foreign-resumed","switches"),second,row("valid","another")]);
    s.sync();
    assert_eq!(count(&s,"SELECT count(*) FROM messages WHERE body LIKE 'foreign%'"),0);
    assert_eq!(count(&s,"SELECT count(*) FROM messages"),3);
    assert_eq!(count(&s,"SELECT count(*) FROM messages WHERE session='another'"),2);
}

#[test]
fn claude_progress_can_revoke_a_project_before_an_implicit_message() {
    let s=Sandbox::new("claude-progress");
    let path=s.claude("scope");
    let local=|id|json!({"uuid":id,"type":"user","timestamp":TS,"cwd":s.root,"message":{"content":id}});
    append(&path,&[local("a")]);
    let mut file=fs::OpenOptions::new().append(true).open(&path).unwrap();
    writeln!(file,r#"{{"type":"progress","cwd":{}}}"#,json!(s.home.join("another"))).unwrap();
    drop(file);
    append(&path,&[json!({"type":"user","timestamp":TS,"message":{"content":"foreign"}}),local("b")]);
    s.sync();
    assert_eq!(count(&s,"SELECT count(*) FROM messages WHERE body='foreign'"),0);
    assert_eq!(count(&s,"SELECT count(*) FROM messages"),2);
}

#[test]
fn claude_scope_checks_cover_late_and_escaped_headers_across_restart() {
    let s = Sandbox::new("claude-late");
    let other = s.home.join("demo_app");
    let mut names = Vec::new();
    for (label, headers) in [
        ("dir", format!(r#""cwd":{}"#, json!(other))),
        ("session", r#""sessionId":"other""#.into()),
        ("both", format!(r#""cwd":{},"sessionId":"other""#, json!(other))),
        ("escaped", format!(r#""c\u0077d":{},"\u0073essionId":"other""#, json!(other))),
    ] {
        for n in [8, 5000] {
            let name = format!("{label}{n}");
            let path = s.claude(&name);
            append(&path, &[json!({"type":"user","uuid":"start","sessionId":name,"cwd":s.root,
                "timestamp":TS,"message":{"content":"start"}})]);
            // Keep type first. A map sorted by key would exercise a different read path.
            let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
            writeln!(file, r#"{{"type":"progress","data":"{}",{headers}}}"#, "x".repeat(n)).unwrap();
            names.push(name);
        }
    }
    s.sync();
    for name in &names {
        append(&s.claude(name), &[
            json!({"type":"assistant","uuid":"a","timestamp":TS,"message":{"stop_reason":"end_turn","content":"foreignreply"}}),
            json!({"type":"user","uuid":"b","timestamp":TS,"message":{"content":"foreignprompt"}}),
            json!({"type":"user","uuid":"c","timestamp":TS,"cwd":s.root,"sessionId":name,"message":{"content":"back"}}),
            json!({"type":"assistant","uuid":"d","timestamp":TS,"message":{"stop_reason":"end_turn","content":"homeanswer"}}),
        ]);
    }
    s.sync();
    assert_eq!(count(&s, "SELECT count(*) FROM messages WHERE body LIKE 'foreign%'"), 0);
    assert_eq!(count(&s, "SELECT count(*) FROM messages WHERE body='homeanswer' AND kind='final'"), names.len());
    s.run(&["index"]);
    let hits = |q| serde_json::from_str::<Value>(&s.run(&["search",q,"--scope","logs","--json"])).unwrap()["total"].clone();
    assert_eq!(hits("foreignprompt"), 0);
    assert_eq!(hits("foreignreply"), 0);
    assert_ne!(hits("homeanswer"), 0);
}

#[test]
fn claude_sidechains_neither_grant_workspace_access_nor_replace_the_parent() {
    let s = Sandbox::new("claude-child");
    let child = json!({"type":"user","isSidechain":true,"sessionId":"child","cwd":s.root,
        "timestamp":TS,"uuid":"child","message":{"content":"childprompt"}});
    let parent = s.claude("parent");
    let outside = s.claude("outside");
    append(&parent, &[
        json!({"type":"user","sessionId":"parent","uuid":"p","cwd":s.root,"timestamp":TS,"message":{"content":"ask"}}),
        child.clone(),
    ]);
    append(&outside, &[
        json!({"type":"user","sessionId":"outside","cwd":s.home,"timestamp":TS,"message":{"content":"other"}}),
        child,
    ]);
    s.sync();
    append(&parent, &[json!({"type":"assistant","sessionId":"parent","uuid":"a","parentUuid":"p",
        "timestamp":TS,"message":{"stop_reason":"end_turn","content":"answer"}})]);
    append(&outside, &[json!({"type":"user","timestamp":TS,"message":{"content":"implicit"}})]);
    s.sync();
    assert_eq!(count(&s, "SELECT count(*) FROM messages"), 2);
    let turns = s.turns();
    assert_eq!(turns.as_array().unwrap().len(), 1);
    assert_eq!(turns[0]["message"]["text"], "ask");
    assert_eq!(turns[0]["reply"]["text"], "answer");
}

#[test]
fn claude_explicit_lineage_follows_the_right_turn_and_excludes_child_descendants() {
    let s = Sandbox::new("claude-links");
    let path = s.claude("main");
    let reply = |id, parent| json!({"type":"assistant","uuid":id,"parentUuid":parent,"timestamp":TS,
        "message":{"content":id,"stop_reason":"end_turn"}});
    let tool = |id, parent| json!({"type":"user","uuid":id,"parentUuid":parent,"timestamp":TS,
        "message":{"content":[{"type":"tool_result","content":"tool body"}]}});
    append(&path, &[
        json!({"type":"user","uuid":"first","cwd":s.root,"timestamp":TS,"message":{"content":"first"}}),
        json!({"type":"assistant","uuid":"call","parentUuid":"first","timestamp":TS,
            "message":{"stop_reason":"tool_use","content":[{"type":"tool_use"}]}}),
        tool("result", "call"),
        json!({"type":"user","uuid":"child","isSidechain":true,"sessionId":"kid","cwd":s.home,
            "timestamp":TS,"message":{"content":"child"}}),
        tool("child-result", "child"),
        json!({"type":"user","uuid":"second","parentUuid":"result","timestamp":TS,"message":{"content":"second"}}),
    ]);
    s.sync();
    append(&path, &[
        reply("blockedchild", "child"), reply("blockedtool", "child-result"),
        json!({"type":"user","uuid":"childprompt","parentUuid":"child","timestamp":TS,"message":{"content":"blockeduser"}}),
        reply("delayed", "result"), reply("orphanreply", "unknown"),
        json!({"type":"assistant","uuid":"current","timestamp":TS,"message":{"content":"current","stop_reason":"end_turn"}}),
    ]);
    s.sync();
    assert_eq!(count(&s, "SELECT COUNT(*) FROM messages WHERE body LIKE 'blocked%'"), 0);
    let turns = s.turns();
    assert_eq!(turns.as_array().unwrap().len(), 2);
    assert_eq!(turns[0]["reply"]["text"], "current");
    assert_eq!(turns[1]["reply"]["text"], "delayed");
    let orphan:String = s.db().query_row("SELECT id FROM messages WHERE body='orphanreply' AND kind='unattributed'
        AND parent_id='' AND turn_id=''", [], |r|r.get(0)).unwrap();
    assert!(s.run(&["catchup", "--id", &orphan, "--json", "--full"]).contains("orphanreply"));
    s.run(&["index"]);
    for term in ["blockedchild", "blockedtool", "blockeduser", "orphanreply"] {
        let saved:Value = serde_json::from_str(&s.run(&["search", term, "--scope", "logs", "--json"])).unwrap();
        assert_eq!(saved["total"], 0, "{term}");
    }
    assert!(s.sync().contains("0 turns"));
}

#[test]
fn claude_parent_identity_never_crosses_workspace_or_session_boundaries() {
    let s = Sandbox::new("claude-segment");
    for (session, outside) in [("same", true), ("changed", false)] {
        let p = s.claude(session);
        append(&p, &[json!({"type":"user","uuid":"first","sessionId":session,"cwd":s.root,
                           "timestamp":TS,"message":{"content":"question"}})]);
        if outside { append(&p, &[json!({"type":"progress","cwd":s.home})]); }
    }
    s.sync();
    for session in ["same","changed"] {
        append(&s.claude(session), &[
            json!({"type":"user","uuid":"next","sessionId":if session=="same" {"same"} else {"different"},
                   "cwd":s.root,"timestamp":TS,"message":{"content":"new"}}),
            json!({"type":"assistant","uuid":"stale","parentUuid":"first","timestamp":TS,
                   "message":{"content":"stale","stop_reason":"end_turn"}}),
            json!({"type":"assistant","uuid":"ok","parentUuid":"next","timestamp":TS,
                   "message":{"content":"right","stop_reason":"end_turn"}}),
        ]);
    }
    s.sync();
    assert_eq!(count(&s,"SELECT count(*) FROM messages WHERE body='stale' AND kind='unattributed' AND parent_id=''"),2);
    assert_eq!(count(&s,"SELECT count(*) FROM messages a JOIN messages p ON a.parent_id=p.id
        WHERE a.body='right' AND p.body='new' AND a.session=p.session"),2);
}

#[test]
fn antigravity_revokes_inherited_scope_even_for_mapped_conversations() {
    let s = Sandbox::new("agy-switch");
    let paths = [agy_files(&s, "mapped", &s.root), agy_files(&s, "candidate", &s.root)];
    let catalog = Connection::open(s.home.join(".gemini/antigravity/conversation_summaries.db")).unwrap();
    catalog.execute("CREATE TABLE conversation_summaries(conversation_id TEXT,workspace_uris TEXT)",[]).unwrap();
    catalog.execute("INSERT INTO conversation_summaries VALUES('mapped',?)",[json!([s.root]).to_string()]).unwrap();
    let input = |step, text| json!({"type":"USER_INPUT","step_index":step,"created_at":TS,"content":text});
    let response = |step, text| json!({"type":"PLANNER_RESPONSE","step_index":step,"created_at":TS,"content":text,"status":"DONE"});
    s.sync();
    for p in &paths {
        append(p, &[
            json!({"type":"USER_INPUT","step_index":2,"created_at":TS,"content":"foreign","cwd":s.root.join("sub")}),
            response(3,"foreignreply"),
        ]);
    }
    s.sync();
    for p in &paths {
        append(p, &[
            input(4,"stilloutside"),
            json!({"type":"USER_INPUT","step_index":5,"created_at":TS,"content":"back","cwd":s.root}),
            response(6,"welcome"),
            json!({"type":"USER_INPUT","step_index":7,"created_at":TS,"content":"child","cwd":s.root,"nesting_depth":1}),
        ]);
    }
    s.sync();
    for p in &paths {
        append(p, &[
            response(8,"childreply"), input(9,"childprompt"),
            json!({"type":"USER_INPUT","step_index":10,"created_at":TS,"content":"main","workspace_uri":s.root,"nesting_depth":0}),
            response(11,"final"),
        ]);
    }
    s.sync();
    assert_eq!(count(&s, "SELECT COUNT(*) FROM messages"),12);
    assert_eq!(count(&s, "SELECT COUNT(*) FROM messages WHERE body IN ('back','welcome','main','final')"),8);
    assert_eq!(count(&s, "SELECT COUNT(*) FROM messages WHERE body LIKE 'child%' OR body LIKE 'foreign%' OR body='stilloutside'"),0);
    s.run(&["index"]);
    let hidden:Value=serde_json::from_str(&s.run(&["search","childreply","--scope","logs","--json"])).unwrap();
    assert_eq!(hidden["total"],0);
}

#[test]
fn claude_late_automated_tool_chain_survives_restarts_without_taking_the_active_turn() {
    let s=Sandbox::new("claude-auto-parent");
    let path=s.claude("main");
    append(&path,&[
        json!({"type":"user","uuid":"job","timestamp":TS,"cwd":s.root,"rowSource":"automation","message":{"content":"schedule"}}),
        json!({"type":"user","uuid":"tool","parentUuid":"job","timestamp":TS,
            "message":{"content":[{"type":"tool_result","content":"tool"}]}}),
        json!({"type":"user","uuid":"ask","timestamp":TS,"cwd":s.root,"message":{"content":"ask"}}),
    ]);
    s.sync();
    append(&path,&[
        json!({"type":"assistant","uuid":"bot","parentUuid":"tool","timestamp":TS,"message":{"content":"latebot","stop_reason":"end_turn"}}),
        json!({"type":"assistant","uuid":"ok","timestamp":TS,"message":{"content":"answer","stop_reason":"end_turn"}}),
    ]);
    let archive=s.root.join(".kb/archive-v3.sqlite");
    let before=fs::read(&archive).unwrap();
    assert!(s.run(&["trace","sync","--dry-run"]).contains("2 turns"));
    assert_eq!(fs::read(&archive).unwrap(),before);
    s.sync();
    assert_eq!(count(&s,"SELECT COUNT(*) FROM messages a JOIN messages q ON q.id=a.parent_id
        WHERE q.body='schedule' AND a.body='latebot' AND a.kind='automation' AND a.turn_id=q.turn_id"),1);
    assert_eq!(s.turns()[0]["reply"]["text"],"answer");
}

fn claude_node(s:&Sandbox, file:&str, name:&str, kind:&str, parent:&str) -> Value {
    let mut v=json!({"type":kind,"uuid":name,"sessionId":file,"timestamp":TS,"cwd":s.root});
    if !parent.is_empty() {v["parentUuid"]=json!(parent);}
    if matches!(kind,"user"|"assistant") {
        v["message"]=json!({"content":format!("{file}{name}"),"stop_reason":"end_turn"});
    }
    v
}

#[test]
fn claude_unordered_chains_converge_with_one_pass_and_after_restart() {
    let mut baseline=None;
    for order in ["UYXVTRC","UXYVTRC","UX|YVTRC","UXVTRC|Y","UVR|T|X|Y"] {
        let s=Sandbox::new("converge");
        let path=s.claude("main");
        let mut detached=None;
        for epoch in order.split('|') {
            for name in epoch.chars() {
                let (kind,parent)=match name {
                    'U'|'V'=>("user",""),'Y'=>("attachment","U"),'X'=>("attachment","Y"),
                    'T'=>("user","X"),'R'=>("assistant","T"),'C'=>("assistant",""),_=>unreachable!()
                };
                let mut row=claude_node(&s,"main",&name.to_string(),kind,parent);
                if name=='T' {
                    row.as_object_mut().unwrap().remove("cwd");
                    row["message"]["content"]=json!([{"type":"tool_result","content":"ignored"}]);
                }
                append(&path,&[row]);
            }
            s.sync();
            if let Ok(id)=s.db().query_row("SELECT id FROM messages WHERE body='mainR' AND kind='unattributed'
                AND parent_id='' AND turn_id=''",[],|r|r.get::<_,String>(0)) {
                assert!(s.run(&["catchup","--id",&id,"--json","--full"]).contains("mainR"));
                assert!(!s.turns().to_string().contains("mainR"));
                detached=Some(id);
            }
        }
        assert!(s.sync().contains("0 turns"));
        let turns=s.turns();
        assert_eq!(turns[0]["message"]["text"],"mainV");
        assert_eq!(turns[1]["reply"]["text"],"mainR","{order}");
        if let Some(id)=detached {assert_eq!(turns[1]["reply"]["id"],id);}
        assert_eq!(count(&s,"SELECT count(*) FROM messages WHERE body='mainT'"),0);
        if !order.contains('C') {continue}
        assert_eq!(turns[0]["reply"]["text"],"mainC");
        assert_eq!(turns, *baseline.get_or_insert_with(||turns.clone()),"{order}");
    }
}

#[test]
fn claude_late_child_excludes_linked_local_prompts_but_keeps_independent_roots() {
    let s=Sandbox::new("child-prompt");
    for name in ["ordered","delayed","after","active"] {
        let p=s.claude(name);
        let node=|id,kind,parent|claude_node(&s,name,id,kind,parent);
        let mut y=node("Y","attachment","");
        y["isSidechain"]=json!(true);
        append(&p,&[node("U","user","")]);
        if name=="ordered" {append(&p,&[y.clone()]);}
        append(&p,&[node("X","user","Y")]);
        if name=="active" {append(&p,&[node("R","assistant","")]);continue}
        if name=="delayed" {append(&p,&[y]);}
        append(&p,&[node("R","assistant","X"),node("V","user",""),node("C","assistant","V")]);
    }
    s.sync();
    let mut y=claude_node(&s,"after","Y","attachment","");
    y["isSidechain"]=json!(true);
    append(&s.claude("after"),&[y]);
    let mut y=claude_node(&s,"active","Y","attachment","");
    y["isSidechain"]=json!(true);
    append(&s.claude("active"),&[y,claude_node(&s,"active","I","assistant","")]);
    let mut fresh=claude_node(&s,"active","Z","user","laterchild");
    fresh["sessionId"]=json!("independent");
    let mut child=claude_node(&s,"active","laterchild","attachment","");
    child["isSidechain"]=json!(true);
    append(&s.claude("active"),&[fresh,child]);
    s.sync();
    let seen:Vec<String>=s.db().prepare("SELECT body FROM messages WHERE body GLOB '*[XR]' ORDER BY body")
        .unwrap().query_map([],|r|r.get(0)).unwrap().collect::<Result<_,_>>().unwrap();
    assert!(seen.is_empty(),"{seen:?}");
    assert_eq!(count(&s,"SELECT count(*) FROM messages WHERE role='user'"),8);
    assert_eq!(count(&s,"SELECT count(*) FROM messages WHERE body='activeZ' AND session='independent'"),1);
    assert_eq!(count(&s,"SELECT count(*) FROM messages a JOIN messages u ON a.parent_id=u.id
        WHERE a.body='activeI' AND u.body='activeU'"),1);
    assert_eq!(count(&s,"SELECT count(*) FROM messages a JOIN messages u ON a.parent_id=u.id
        WHERE a.body=a.session||'C' AND u.body=a.session||'V'"),3);
}

#[test]
fn claude_long_reversed_chain_resolves_without_a_depth_cutoff() {
    let s=Sandbox::new("long");
    let p=s.claude("long");
    let mut rows=vec![claude_node(&s,"long","U","user",""),claude_node(&s,"long","R","assistant","0")];
    for i in 0..4096 {
        rows.push(claude_node(&s,"long",&i.to_string(),"attachment",&(i+1).to_string()));
    }
    append(&p,&rows);
    s.sync();
    append(&p,&[claude_node(&s,"long","4096","attachment","U")]);
    s.sync();
    assert_eq!(s.turns()[0]["reply"]["text"],"longR");
    assert_eq!(count(&s,"SELECT count(*) FROM trace_links WHERE kind='pending'"),0);
}

#[test]
fn claude_pending_branches_require_unique_local_evidence_and_exclude_late_children() {
    let s=Sandbox::new("pending");
    let names=["absent","loop","fork","conflict","conflictafter","outside","switch","otherfile","badrow",
        "child","childafter","automatic","replay"];
    for name in names {
        let node=|id,kind,parent|claude_node(&s,name,id,kind,parent);
        let p=s.claude(name);
        let mut u=node("U","user","");
        if name=="automatic" {u["rowSource"]=json!("automation");}
        append(&p,&[u,node("X","attachment","Y")]);
        if name=="conflictafter" {append(&p,&[node("Y","attachment","U")]);}
        if matches!(name,"childafter"|"conflictafter"|"automatic") {append(&p,&[node("R","assistant","X")]);}
    }
    s.sync();
    assert_eq!(count(&s,"SELECT count(*) FROM messages WHERE body='childafterR' AND kind='unattributed'"),1);
    for name in names {
        let node=|id,kind,parent|claude_node(&s,name,id,kind,parent);
        let p=s.claude(name);
        let mut y=node("Y","attachment","U");
        match name {
            "child"|"childafter"=>y["isSidechain"]=json!(true),
            "loop"=>y["parentUuid"]=json!("X"),
            "outside"=>y["cwd"]=json!(s.home),
            "switch"=>y["sessionId"]=json!("elsewhere"),
            "otherfile"=>append(&s.claude("unrelated"),&[y.clone()]),
            "badrow"=>writeln!(fs::OpenOptions::new().append(true).open(&p).unwrap(),"{{broken").unwrap(),
            _=>{}
        }
        if !matches!(name,"absent"|"otherfile"|"conflictafter") {append(&p,&[y.clone()]);}
        if name=="replay" {append(&p,&[y]);}
        if matches!(name,"fork"|"conflict"|"conflictafter") {append(&p,&[node("V","user","")]);}
        if name.starts_with("conflict") {append(&p,&[node("Y","attachment","V"),node("Y","attachment","U")]);}
        if !matches!(name,"childafter"|"conflictafter"|"automatic") {append(&p,&[node("R","assistant","X")]);}
    }
    let original=fs::read(s.claude("childafter")).unwrap();
    let archive=s.root.join(".kb/archive-v3.sqlite");
    let before=fs::read(&archive).unwrap();
    s.run(&["trace","sync","--dry-run"]);
    assert_eq!(fs::read(&archive).unwrap(),before);
    s.sync();
    assert_eq!(fs::read(s.claude("childafter")).unwrap(),original);
    assert_eq!(count(&s,"SELECT count(*) FROM messages WHERE body IN ('childR','childafterR')"),0);
    assert_eq!(count(&s,"SELECT count(*) FROM messages a JOIN messages p ON a.parent_id=p.id AND a.turn_id=p.id
        WHERE a.body IN ('forkR','replayR','automaticR') AND p.body=a.session||'U' AND
        a.kind=CASE WHEN a.session='automatic' THEN 'automation' ELSE 'final' END"),3);
    assert_eq!(count(&s,"SELECT count(*) FROM messages WHERE kind='unattributed' AND parent_id='' AND turn_id=''"),8);
    s.run(&["index"]);
    for text in ["loopR","absentR","conflictafterR","childafterR","automaticR"] {
        let result:Value=serde_json::from_str(&s.run(&["search",text,"--scope","logs","--json"])).unwrap();
        assert_eq!(result["total"],0,"{text}");
    }
    assert!(s.sync().contains("0 turns"));
}

fn simulate_old_links(s:&Sandbox, empty:bool) {
    s.db().execute("DROP TABLE trace_links",[]).unwrap();
    if empty {
        s.db().execute("CREATE TABLE trace_links(source BLOB,node BLOB,segment INTEGER,owner BLOB,kind TEXT NOT NULL,
            PRIMARY KEY(source,node)) WITHOUT ROWID",[]).unwrap();
    }
}

#[test]
fn codex_only_preview_can_add_claude_links_without_losing_messages() {
    for empty in [true,false] {
        let s=Sandbox::new("codex-only");
        append(&s.rollout(),&[start("a"),event("user_message","preserved")]);
        s.sync();
        let original=s.turns()[0]["message"]["id"].clone();
        simulate_old_links(&s,empty);
        append(&s.claude("new"),&[claude_node(&s,"new","Q","user",""),claude_node(&s,"new","R","assistant","Q")]);
        s.run(&["trace","sync","--dry-run"]);
        assert_eq!(count(&s,"SELECT count(*) FROM pragma_table_info('trace_links') WHERE name='parent'"),0);
        s.sync();
        assert_eq!(count(&s,"SELECT count(*) FROM messages"),3);
        assert_eq!(count(&s,"SELECT count(*) FROM messages WHERE body='newR' AND kind='final'"),1);
        assert!(s.run(&["catchup","--id",original.as_str().unwrap(),"--json","--full"]).contains("preserved"));
    }
}

#[test]
fn old_preview_requires_isolated_rebuild_before_writing() {
    for fixture in ["no-table","old-table","old-links-only"] {
        let s=Sandbox::new("preview-boundary");
        if fixture!="old-links-only" {agy_files(&s,"alpha",&s.root);}
        s.sync();
        simulate_old_links(&s,fixture!="no-table");
        if fixture=="old-links-only" {
            s.db().execute("INSERT INTO trace_links VALUES(zeroblob(32),zeroblob(32),0,NULL,'child')",[]).unwrap();
        }
        let archive=s.root.join(".kb/archive-v3.sqlite");
        let before=fs::read(&archive).unwrap();
        for args in [&["trace","sync"][..], &["trace","sync","--dry-run"]] {
            let result=s.command(args).output().unwrap();
            assert!(!result.status.success());
            assert!(String::from_utf8_lossy(&result.stderr).contains("fresh workspace"));
            assert_eq!(fs::read(&archive).unwrap(),before);
        }
    }
}
