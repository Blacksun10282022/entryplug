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
    fn run(&self, args: &[&str]) -> String {
        let result = Command::new(env!("CARGO_BIN_EXE_plug"))
            .arg("--root")
            .arg(&self.root)
            .args(args)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("CLAUDE_CONFIG_DIR", self.home.join(".claude"))
            .env("CODEX_HOME", self.home.join(".codex"))
            .env_remove("PLUG_ROOT")
            .env_remove("PLUG_TRACE_SOURCES")
            .output()
            .unwrap();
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

#[test]
fn projected_status_updates_without_changing_projection_offsets_or_duplicating_rows() {
    let s = Sandbox::new("database");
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
