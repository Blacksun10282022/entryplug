mod support;

use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

const TS: &str = "2026-12-09T05:55:00.000Z";

// A quote alone is not a new owner request. A reply to it must not relabel the
// preceding completed request even if the quote points at that earlier reply.
#[test]
fn claude_quote_only_severs_prior_reply_ownership() {
    for (body,stop) in [("unrelated response","end_turn"), ("","interrupted")] {
        let s=Sandbox::new("quote-stop");
        let path=s.claude("q");
        let row=|uuid,role,parent,text,reason| json!({"sessionId":"q","cwd":s.root,"type":role,
            "uuid":uuid,"parentUuid":parent,"timestamp":TS,"message":{"role":role,"content":text,"stop_reason":reason}});
        append(&path,&[row("u","user","","original prompt",""),row("a","assistant","u","original reply","end_turn"),
            row("q","user","a","> pasted statement","")]);
        s.sync();
        append(&path,&[row("b","assistant","q",body,stop)]);
        s.sync();
        let t=s.turns();
        assert_eq!(t.as_array().unwrap().len(),1);
        assert_eq!(t[0]["reply"]["text"],"original reply");
        assert_eq!(t[0]["reply_status"],"complete");
    }
}

// A textless cancellation follows its explicit parent even if the parent arrives
// later. A revoked descendant cannot leave a sticky interruption on the prompt.
#[test]
fn claude_empty_stop_resolves_late_links_and_withdraws_from_children() {
    let s=Sandbox::new("late-empty-stop");
    let path=s.claude("trace");
    let node=|id,ty,par,text,stop,side| json!({"uuid":id,"type":ty,"parentUuid":par,
        "cwd":s.root,"sessionId":"trace","isSidechain":side,"timestamp":TS,
        "message":{"role":ty,"content":text,"stop_reason":stop}});
    append(&path,&[node("b","assistant","x","","interrupted",false)]);
    s.sync();
    append(&path,&[node("x","attachment","u","","",false),node("u","user","","first","",false)]);
    s.sync();
    assert_eq!(s.turns()[0]["reply_status"],"interrupted");
    assert!(s.turns()[0]["reply"].is_null());
    append(&path,&[node("x","attachment","u","","",true)]);
    s.sync();
    assert_eq!(s.turns()[0]["reply_status"],"unknown");
}

struct Sandbox {
    home: PathBuf,
    root: PathBuf,
}
impl Sandbox {
    fn new(case: &str) -> Self {
        let home = support::temp_dir().join(format!(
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
fn assert_messages_and_boundaries(s:&Sandbox,messages:usize,boundaries:usize) {
    assert_eq!(count(s,"SELECT count(*) FROM messages WHERE kind<>'scope_break'"),messages);
    assert_eq!(count(s,"SELECT count(*) FROM messages WHERE kind='scope_break'"),boundaries);
    assert_eq!(count(s,"SELECT count(*) FROM messages WHERE kind='scope_break' AND role='automation' AND body=''"),boundaries);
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
    assert_messages_and_boundaries(&s,2,1);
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
fn claude_and_antigravity_switches_never_join_a_short_answer_to_a_previous_project() {
    let s=Sandbox::new("scope-return");
    let path=s.claude("Bluebell");
    let row=|id:&str,role:&str,cwd:&Path,text:&str|json!({"type":role,"timestamp":TS,"uuid":id,
        "sessionId":"Bluebell","cwd":cwd,"message":{"content":text,"stop_reason":"end_turn"}});
    append(&path,&[row("1","user",&s.root,"Bluebell draft"),row("2","assistant",&s.root,"Publish?")]);
    let agy=agy_files(&s,"Bluebell",&s.root);
    let step=|i:u64,cwd:&Path,t:&str|json!({"type":"USER_INPUT","created_at":TS,"step_index":i,"cwd":cwd,"content":t});
    s.sync();
    append(&path,&[row("3","user",&s.home,"foreign plan"),row("4","assistant",&s.home,"Call now?")]);
    append(&agy,&[step(2,&s.home,"foreign plan")]);
    s.sync();
    append(&path,&[row("5","user",&s.root,"yes")]);
    append(&agy,&[step(3,&s.root,"yes")]);
    for upgrade in [false,true] {
        if upgrade {
            // Model a pre-boundary archive. The replayed marker has a higher
            // rowid than both prompts despite its earlier native ordinal.
            s.db().execute_batch("DELETE FROM messages WHERE kind='scope_break';
                UPDATE messages SET ordinal=3 WHERE body='yes';
                UPDATE trace_sources SET cursor=json_remove(cursor,'$.scope_markers')").unwrap();
        }
        s.sync();
        assert_eq!(count(&s,"SELECT count(*) FROM messages WHERE body='yes'"),2);
        assert_eq!(count(&s,"SELECT count(*) FROM messages WHERE body LIKE 'foreign%'"),0);
        for args in [vec!["catchup","--topic","Bluebell","--json"],
            vec!["catchup","--topic","Bluebell","--blind","--json"],
            vec!["handoff","open","--topic","Bluebell","--focus","test"]] {
            assert!(!s.run(&args).contains("\"yes\""));
        }
        for it in s.turns().as_array().unwrap() {
            if it["message"]["text"]=="yes" {assert!(it["preceding_context"].is_null());}
        }
        assert_eq!(count(&s,"SELECT count(*) FROM messages WHERE kind='scope_break' AND body=''"),2);
        assert!(s.sync().contains("0 turns"));
    }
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
    assert_messages_and_boundaries(&s,3,2);
    assert_eq!(report()["scope_breaks"],2);
    assert_eq!(report()["checked_messages"],3+2);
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
    assert_messages_and_boundaries(&s,6,2);
    assert_eq!(report()["scope_breaks"],2);
    assert_eq!(report()["checked_messages"],6+2);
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
    assert_messages_and_boundaries(&s,3,1);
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
    assert_messages_and_boundaries(&s,2,1);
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
    assert_messages_and_boundaries(&s,12,4);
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

#[test]
fn claude_late_sidechain_revokes_all_markdown_parts_across_sync() {
    fn all_rows(s: &Sandbox) -> Vec<(String, String, String, String, String)> {
        let db = s.db();
        let mut stmt = db
            .prepare("SELECT id, role, kind, body, status FROM messages ORDER BY id")
            .unwrap();
        let rows: Vec<(String, String, String, String, String)> = stmt
            .query_map(params![], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })
            .unwrap()
            .map(|row| row.unwrap())
            .collect();
        rows
    }
    fn count_body(s: &Sandbox, body: &str) -> i64 {
        let db = s.db();
        let count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE body = ?1",
                params![body],
                |row| row.get::<_, i64>(0),
            )
            .unwrap();
        count
    }

    let s = Sandbox::new("md-late");
    let file = "md-rev";
    let log = s.claude(file);

    let v_quote = "> quote-kept-md";
    let v_comment = "comment-kept-md";
    let v_parts = [("quote", "quote", v_quote), ("user", "annotation", v_comment)];
    let x_quote = "> quote-drop-md";
    let x_comment = "comment-drop-md";
    let x_parts = [("quote", "quote", x_quote), ("user", "annotation", x_comment)];

    let u = claude_node(&s, file, "u-keep", "user", "");
    let mut x = claude_node(&s, file, "x-drop", "user", "y-side");
    x["message"]["content"] = json!(format!("{x_quote}\n{x_comment}"));
    let r = claude_node(&s, file, "r-drop", "assistant", "x-drop");
    let mut v = claude_node(&s, file, "v-keep", "user", "");
    v["message"]["content"] = json!(format!("{v_quote}\n{v_comment}"));

    let u_body = format!("{file}u-keep");
    let r_body = format!("{file}r-drop");
    let y_body = format!("{file}y-side");
    let w_body = format!("{file}w-keep");
    let kept_plain = [&u_body];
    let descendants = [&r_body];
    let post_plain = [&w_body];

    append(&log, &[u, x, r, v]);
    s.sync();

    let before = all_rows(&s);
    assert_eq!(
        before.len(),
        kept_plain.len() + x_parts.len() + descendants.len() + v_parts.len(),
        "all valid and pending-parent markdown parts must exist before exclusion: {before:?}"
    );
    assert!(before.iter().any(|row| row.1 == "user" && row.3 == u_body));
    assert!(before.iter().any(|row| row.3 == r_body));
    for &(role, kind, body) in &v_parts {
        assert!(
            before
                .iter()
                .any(|row| row.1 == role && row.2 == kind && row.3 == body),
            "missing valid markdown part ({role}, {kind}, {body}) before exclusion: {before:?}"
        );
    }
    for &(role, kind, body) in &x_parts {
        assert!(
            before
                .iter()
                .any(|row| row.1 == role && row.2 == kind && row.3 == body),
            "missing pending markdown part ({role}, {kind}, {body}) before exclusion: {before:?}"
        );
    }
    let kept_before: Vec<_> = before
        .iter()
        .filter(|row| row.3 == u_body || v_parts.iter().any(|&(_, _, b)| row.3 == b))
        .cloned()
        .collect();
    assert_eq!(kept_before.len(), kept_plain.len() + v_parts.len());

    let mut y = claude_node(&s, file, "y-side", "user", "");
    y["isSidechain"] = json!(true);
    let w = claude_node(&s, file, "w-keep", "user", "");
    append(&log, &[y, w]);
    s.sync();

    let after = all_rows(&s);
    assert_eq!(
        after.len(),
        kept_before.len() + post_plain.len(),
        "only independent prompts should remain after late sidechain exclusion: {after:?}"
    );
    for &(_, _, body) in &x_parts {
        assert_eq!(
            count_body(&s, body),
            0,
            "excluded markdown part survived in messages: {body}"
        );
    }
    assert_eq!(count_body(&s, &r_body), 0, "descendant survived in messages");
    assert_eq!(
        count_body(&s, &y_body),
        0,
        "sidechain root inserted in messages"
    );
    assert!(after.iter().any(|row| row.1 == "user" && row.3 == w_body));
    let kept_after: Vec<_> = after
        .iter()
        .filter(|row| row.3 != w_body)
        .cloned()
        .collect();
    assert_eq!(
        kept_after, kept_before,
        "independent prompts and valid markdown parts must keep identical identity and status"
    );

    let turns = s.turns().to_string();
    for &(_, _, body) in &x_parts {
        assert!(
            !turns.contains(body),
            "excluded markdown part leaked into catchup turns: {body}"
        );
    }
    assert!(!turns.contains(r_body.as_str()));
    assert!(!turns.contains(y_body.as_str()));
}

#[test]
fn claude_late_sidechain_revokes_all_two_question_parts_across_sync() {
    fn all_rows(s: &Sandbox) -> Vec<(String, String, String, String, String)> {
        let db = s.db();
        let mut stmt = db
            .prepare("SELECT id, role, kind, body, status FROM messages ORDER BY id")
            .unwrap();
        let rows: Vec<(String, String, String, String, String)> = stmt
            .query_map(params![], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })
            .unwrap()
            .map(|row| row.unwrap())
            .collect();
        rows
    }
    fn count_body(s: &Sandbox, body: &str) -> i64 {
        let db = s.db();
        let count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE body = ?1",
                params![body],
                |row| row.get::<_, i64>(0),
            )
            .unwrap();
        count
    }
    fn question_envelope(pairs: &[(&str, &str)]) -> String {
        let items: Vec<Value> = pairs
            .iter()
            .map(|&(q, a)| json!({"question": q, "answer": a}))
            .collect();
        format!(
            "<send_user_message_question_reply>{}</send_user_message_question_reply>",
            Value::Array(items)
        )
    }
    fn expected_parts<'a>(
        pairs: &[(&'a str, &'a str)],
    ) -> Vec<(&'static str, &'static str, &'a str)> {
        pairs
            .iter()
            .flat_map(|&(q, a)| [("quote", "quote", q), ("user", "annotation", a)])
            .collect()
    }

    let s = Sandbox::new("qr-late");
    let file = "qr-rev";
    let log = s.claude(file);

    let v_pairs = [
        ("kept-question-one", "kept-answer-one"),
        ("kept-question-two", "kept-answer-two"),
    ];
    let x_pairs = [
        ("drop-question-one", "drop-answer-one"),
        ("drop-question-two", "drop-answer-two"),
    ];
    let v_parts = expected_parts(&v_pairs);
    let x_parts = expected_parts(&x_pairs);

    let u = claude_node(&s, file, "u-keep", "user", "");
    let mut x = claude_node(&s, file, "x-drop", "user", "y-side");
    x["message"]["content"] = json!(question_envelope(&x_pairs));
    let r = claude_node(&s, file, "r-drop", "assistant", "x-drop");
    let mut v = claude_node(&s, file, "v-keep", "user", "");
    v["message"]["content"] = json!(question_envelope(&v_pairs));

    let u_body = format!("{file}u-keep");
    let r_body = format!("{file}r-drop");
    let y_body = format!("{file}y-side");
    let w_body = format!("{file}w-keep");
    let kept_plain = [&u_body];
    let descendants = [&r_body];
    let post_plain = [&w_body];

    append(&log, &[u, x, r, v]);
    s.sync();

    let before = all_rows(&s);
    assert_eq!(
        before.len(),
        kept_plain.len() + x_parts.len() + descendants.len() + v_parts.len(),
        "all valid and pending-parent question-reply parts must exist before exclusion: {before:?}"
    );
    assert!(before.iter().any(|row| row.1 == "user" && row.3 == u_body));
    assert!(before.iter().any(|row| row.3 == r_body));
    for &(role, kind, body) in &v_parts {
        assert!(
            before
                .iter()
                .any(|row| row.1 == role && row.2 == kind && row.3 == body),
            "missing valid question-reply part ({role}, {kind}, {body}) before exclusion: {before:?}"
        );
    }
    for &(role, kind, body) in &x_parts {
        assert!(
            before
                .iter()
                .any(|row| row.1 == role && row.2 == kind && row.3 == body),
            "missing pending question-reply part ({role}, {kind}, {body}) before exclusion: {before:?}"
        );
    }
    let kept_before: Vec<_> = before
        .iter()
        .filter(|row| row.3 == u_body || v_parts.iter().any(|&(_, _, b)| row.3 == b))
        .cloned()
        .collect();
    assert_eq!(kept_before.len(), kept_plain.len() + v_parts.len());

    let mut y = claude_node(&s, file, "y-side", "user", "");
    y["isSidechain"] = json!(true);
    let w = claude_node(&s, file, "w-keep", "user", "");
    append(&log, &[y, w]);
    s.sync();

    let after = all_rows(&s);
    assert_eq!(
        after.len(),
        kept_before.len() + post_plain.len(),
        "only independent prompts should remain after late sidechain exclusion: {after:?}"
    );
    for &(_, _, body) in &x_parts {
        assert_eq!(
            count_body(&s, body),
            0,
            "excluded question-reply part survived in messages: {body}"
        );
    }
    assert_eq!(count_body(&s, &r_body), 0, "descendant survived in messages");
    assert_eq!(
        count_body(&s, &y_body),
        0,
        "sidechain root inserted in messages"
    );
    assert!(after.iter().any(|row| row.1 == "user" && row.3 == w_body));
    let kept_after: Vec<_> = after
        .iter()
        .filter(|row| row.3 != w_body)
        .cloned()
        .collect();
    assert_eq!(
        kept_after, kept_before,
        "independent prompts and valid question-reply parts must keep identical identity and status"
    );

    let turns = s.turns().to_string();
    for &(_, _, body) in &x_parts {
        assert!(
            !turns.contains(body),
            "excluded question-reply part leaked into catchup turns: {body}"
        );
    }
    assert!(!turns.contains(r_body.as_str()));
    assert!(!turns.contains(y_body.as_str()));
}

#[test]
fn claude_late_sidechain_revocation_keeps_same_text_multipart_sibling() {
    fn all_rows(s: &Sandbox) -> Vec<(String, String, String, String, String)> {
        let db = s.db();
        let mut stmt = db
            .prepare("SELECT id, role, kind, body, status FROM messages ORDER BY id")
            .unwrap();
        let rows: Vec<(String, String, String, String, String)> = stmt
            .query_map(params![], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })
            .unwrap()
            .map(|row| row.unwrap())
            .collect();
        rows
    }
    fn count_by_id(s: &Sandbox, id: &str) -> i64 {
        let db = s.db();
        let count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE id = ?1",
                params![id],
                |row| row.get::<_, i64>(0),
            )
            .unwrap();
        count
    }
    fn count_body(s: &Sandbox, body: &str) -> i64 {
        let db = s.db();
        let count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE body = ?1",
                params![body],
                |row| row.get::<_, i64>(0),
            )
            .unwrap();
        count
    }

    let s = Sandbox::new("dup-late");
    let file = "dup-rev";
    let log = s.claude(file);

    let quote = "> shared-quote-excerpt";
    let comment = "shared-comment-note";
    let md = format!("{quote}\n{comment}");
    let parts = [("quote", "quote", quote), ("user", "annotation", comment)];

    let u_body = format!("{file}u-keep");
    let r_body = format!("{file}r-drop");
    let y_body = format!("{file}y-side");
    let kept_plain = [&u_body];
    let descendants = [&r_body];

    let u = claude_node(&s, file, "u-keep", "user", "");
    let mut v = claude_node(&s, file, "v-keep", "user", "");
    v["message"]["content"] = json!(&md);
    append(&log, &[u, v]);
    s.sync();

    let kept_before = all_rows(&s);
    assert_eq!(kept_before.len(), kept_plain.len() + parts.len());
    assert!(kept_before.iter().any(|row| row.1 == "user" && row.3 == u_body));
    for &(role, kind, body) in &parts {
        assert!(
            kept_before
                .iter()
                .any(|row| row.1 == role && row.2 == kind && row.3 == body),
            "missing valid sibling part ({role}, {kind}, {body}): {kept_before:?}"
        );
    }

    let mut x = claude_node(&s, file, "x-drop", "user", "y-side");
    x["timestamp"] = json!("2026-12-09T05:55:01.000Z");
    x["message"]["content"] = json!(&md);
    let mut r = claude_node(&s, file, "r-drop", "assistant", "x-drop");
    r["timestamp"] = json!("2026-12-09T05:55:01.000Z");
    append(&log, &[x, r]);
    s.sync();

    let mid = all_rows(&s);
    assert_eq!(
        mid.len(),
        kept_before.len() + parts.len() + descendants.len(),
        "pending same-text multi-part user and descendant must be stored before exclusion: {mid:?}"
    );
    for kept in &kept_before {
        assert!(mid.contains(kept));
    }
    let added: Vec<_> = mid
        .iter()
        .filter(|row| !kept_before.iter().any(|k| k.0 == row.0))
        .cloned()
        .collect();
    assert_eq!(added.len(), parts.len() + descendants.len());
    for &(role, kind, body) in &parts {
        assert!(
            added
                .iter()
                .any(|row| row.1 == role && row.2 == kind && row.3 == body),
            "missing pending part ({role}, {kind}, {body}) before exclusion: {added:?}"
        );
    }
    assert!(added.iter().any(|row| row.3 == r_body));
    let dropped_ids: Vec<String> = added.iter().map(|row| row.0.clone()).collect();

    let mut y = claude_node(&s, file, "y-side", "user", "");
    y["timestamp"] = json!("2026-12-09T05:55:02.000Z");
    y["isSidechain"] = json!(true);
    append(&log, &[y]);
    s.sync();

    for id in &dropped_ids {
        assert_eq!(
            count_by_id(&s, id),
            0,
            "excluded multi-part or descendant id survived in messages: {id}"
        );
    }
    assert_eq!(count_body(&s, &r_body), 0, "descendant survived in messages");
    assert_eq!(
        count_body(&s, &y_body),
        0,
        "sidechain root inserted in messages"
    );

    let after = all_rows(&s);
    assert_eq!(
        after, kept_before,
        "independent prompt and same-text multi-part sibling must stay untouched"
    );

    let turns = s.turns().to_string();
    assert!(!turns.contains(r_body.as_str()));
    assert!(!turns.contains(y_body.as_str()));
}

#[test]
fn claude_quoted_forwarded_automatically_keeps_indecision_over_automation_and_tool_result() {
    let s = Sandbox::new("claude-indecision");
    let mut u1 = claude_node(&s, "relay", "u1", "user", "");
    u1["message"]["content"] = json!(
        "The notice says 'forwarded automatically', and I am still undecided whether to keep or remove the relay."
    );
    let mut a1 = claude_node(&s, "relay", "a1", "assistant", "u1");
    a1["message"]["content"] = json!("Checking current relay settings.");
    a1["message"]["stop_reason"] = json!("tool_use");
    let mut u2 = claude_node(&s, "relay", "u2", "user", "a1");
    u2["message"]["content"] = json!([{
        "type": "tool_result",
        "tool_use_id": "call-1",
        "content": "TOOL_DECISION: remove the relay immediately."
    }]);
    let mut u2b = claude_node(&s, "relay", "u2b", "user", "u2");
    u2b["message"]["content"] =
        json!("<tool_result>TAG_DECISION: keep the relay permanently.</tool_result>");
    let mut a2 = claude_node(&s, "relay", "a2", "assistant", "u2b");
    a2["message"]["content"] = json!("No change applied; waiting on your call.");
    let mut u3 = claude_node(&s, "relay", "u3", "user", "a2");
    u3["rowSource"] = json!("automation");
    u3["message"]["content"] = json!("AUTO_DECISION: disable the relay now.");

    append(&s.claude("relay"), &[u1, a1, u2, u2b, a2, u3]);
    s.sync();

    let turns = s.turns();
    let list = turns.as_array().unwrap();
    assert_eq!(list.len(), 1, "{turns}");
    let out = turns.to_string();
    assert!(out.contains("'forwarded automatically'"), "{out}");
    assert!(out.contains("still undecided"), "{out}");
    assert!(!out.contains("TOOL_DECISION"), "{out}");
    assert!(!out.contains("TAG_DECISION"), "{out}");
    assert!(!out.contains("AUTO_DECISION"), "{out}");
}

#[test]
fn claude_late_sidechain_withdraws_multipart_isolated() {
    const FORK_UUID: &str = "11111111-1111-4111-8111-111111111111";
    const SHARED_MD: &str = "> shared quote alpha\nshared comment beta";
    const FORK_MD: &str = "> fork quote alpha\nfork comment alpha";
    const QA_XML: &str = r#"<send_user_message_question_reply>[{"question":"q1","answer":"drop ans one"},{"question":"q2","answer":"drop ans two"}]</send_user_message_question_reply>"#;
    type Row = (String, String, String, String, String, String, String, String);

    let s = Sandbox::new("late-sidechain-multipart");
    let alpha = s.claude("alpha");
    let beta = s.claude("beta");
    let gamma = s.claude("gamma");
    let node = |file: &str, name: &str, kind: &str, parent: &str, text: &str| {
        let mut v = claude_node(&s, file, name, kind, parent);
        v["message"]["content"] = json!(text);
        v
    };
    let side = |file: &str, name: &str| {
        let mut v = claude_node(&s, file, name, "user", "");
        v["isSidechain"] = json!(true);
        v
    };
    let rows = || -> Vec<Row> {
        let db = s.db();
        let mut st = db
            .prepare(
                "SELECT id,session,role,status,kind,body,turn_id,parent_id \
                 FROM messages ORDER BY id",
            )
            .unwrap();
        let out: Vec<Row> = st
            .query_map(params![], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                ))
            })
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        out
    };
    let count = |list: &[Row], needle: &str| -> usize {
        list.iter().filter(|r| r.5.contains(needle)).count()
    };

    append(
        &alpha,
        &[
            node("alpha", "L9", "user", "", "alpha valid root"),
            node("alpha", "L9r", "assistant", "L9", "alpha root reply"),
            node("alpha", "L2", "user", "L9r", SHARED_MD),
            node("alpha", "L3", "assistant", "L2", "alpha valid reply"),
            node("alpha", FORK_UUID, "user", "L9", FORK_MD),
            node("alpha", "L4", "assistant", FORK_UUID, "alpha fork reply"),
        ],
    );
    s.sync();
    let alpha_rows = rows();
    assert_eq!(count(&alpha_rows, "shared quote alpha"), 1);
    assert_eq!(count(&alpha_rows, "shared comment beta"), 1);
    assert!(
        alpha_rows
            .iter()
            .filter(|r| r.5.contains("shared quote alpha") || r.5.contains("shared comment beta"))
            .count()
            >= 2
    );
    assert_eq!(count(&alpha_rows, "fork quote alpha"), 1);
    assert_eq!(count(&alpha_rows, "fork comment alpha"), 1);
    assert!(
        alpha_rows
            .iter()
            .filter(|r| r.5.contains("fork quote alpha") || r.5.contains("fork comment alpha"))
            .count()
            >= 2
    );
    assert_eq!(count(&alpha_rows, "alpha valid reply"), 1);
    assert_eq!(count(&alpha_rows, "alpha fork reply"), 1);

    append(
        &beta,
        &[
            node("beta", "L1", "user", "", "beta keep intro"),
            node("beta", "L1r", "assistant", "L1", "beta keep intro reply"),
            node("beta", "L2", "user", "L9", SHARED_MD),
            node("beta", "L3", "assistant", "L2", "beta drop reply one"),
            node("beta", "L4", "user", "L3", QA_XML),
            node("beta", "L5", "assistant", "L4", "beta drop reply two"),
        ],
    );
    append(
        &gamma,
        &[
            node("gamma", "g-keep", "user", "", "gamma keep turn"),
            node("gamma", "g-keep-r", "assistant", "g-keep", "gamma keep reply"),
            node("gamma", FORK_UUID, "user", "L9", FORK_MD),
            node(
                "gamma",
                "L2",
                "user",
                "L9",
                "> gamma drop quote\ngamma drop comment",
            ),
            node("gamma", "L3", "assistant", "L2", "gamma drop reply"),
        ],
    );
    s.sync();
    let mid_rows = rows();
    assert!(alpha_rows.iter().all(|r| mid_rows.contains(r)));
    assert_eq!(count(&mid_rows, "fork quote alpha"), 1);
    assert_eq!(count(&mid_rows, "fork comment alpha"), 1);
    assert_eq!(count(&mid_rows, "shared quote alpha"), 2);
    assert_eq!(count(&mid_rows, "shared comment beta"), 2);
    assert_eq!(count(&mid_rows, "beta drop reply one"), 1);
    assert!(count(&mid_rows, "drop ans one") >= 1);
    assert!(count(&mid_rows, "drop ans two") >= 1);
    assert!(
        mid_rows
            .iter()
            .filter(|r| r.5.contains("drop ans one") || r.5.contains("drop ans two"))
            .count()
            >= 2
    );
    assert_eq!(count(&mid_rows, "beta drop reply two"), 1);
    assert_eq!(count(&mid_rows, "gamma drop quote"), 1);
    assert_eq!(count(&mid_rows, "gamma drop comment"), 1);
    assert_eq!(count(&mid_rows, "gamma drop reply"), 1);

    let mut expected_keep: Vec<Row> = mid_rows
        .iter()
        .filter(|r| {
            alpha_rows.contains(r)
                || r.5.contains("beta keep intro")
                || r.5.contains("gamma keep")
        })
        .cloned()
        .collect();
    assert_eq!(expected_keep.len(), alpha_rows.len() + 4);

    append(
        &beta,
        &[
            node("beta", "L20", "user", "L1r", SHARED_MD),
            node("beta", "L21", "assistant", "L20", "beta keep tail reply"),
        ],
    );
    s.sync();
    let before_dry = rows();
    let beta_v_rows: Vec<Row> = before_dry
        .iter()
        .filter(|r| !mid_rows.contains(r))
        .cloned()
        .collect();
    assert_eq!(count(&beta_v_rows, "shared quote alpha"), 1);
    assert_eq!(count(&beta_v_rows, "shared comment beta"), 1);
    assert_eq!(count(&beta_v_rows, "beta keep tail reply"), 1);
    assert!(beta_v_rows.len() >= 3);
    assert_eq!(count(&before_dry, "shared quote alpha"), 3);
    assert_eq!(count(&before_dry, "shared comment beta"), 3);

    expected_keep.extend(beta_v_rows);
    expected_keep.sort_by(|a, b| a.0.cmp(&b.0));
    let turns_before_dry = s.turns();

    append(
        &beta,
        &[
            side("beta", "L9"),
            node(
                "beta",
                "L6",
                "user",
                "L9",
                "> ordered drop quote\nordered drop comment",
            ),
        ],
    );
    append(&gamma, &[side("gamma", "L9")]);

    s.run(&["trace", "sync", "--dry-run"]);
    assert_eq!(rows(), before_dry);
    assert_eq!(s.turns(), turns_before_dry);

    s.sync();
    assert_eq!(rows(), expected_keep);

    let turns_after = s.turns().to_string();
    for keep in [
        "alpha valid reply",
        "alpha fork reply",
        "beta keep intro",
        "beta keep intro reply",
        "beta keep tail reply",
        "gamma keep turn",
        "gamma keep reply",
        "shared comment beta",
        "fork comment alpha",
    ] {
        assert!(turns_after.contains(keep), "missing {keep}: {turns_after}");
    }
    for drop in [
        "beta drop reply one",
        "drop ans one",
        "drop ans two",
        "beta drop reply two",
        "ordered drop quote",
        "ordered drop comment",
        "gamma drop quote",
        "gamma drop comment",
        "gamma drop reply",
        "betaL9",
        "gammaL9",
    ] {
        assert!(!turns_after.contains(drop), "leaked {drop}: {turns_after}");
    }

    s.sync();
    assert_eq!(rows(), expected_keep);
}

#[test]
fn claude_appended_sidechain_reclassifies_prior_ordinary_branch() {
    type MsgRow = (String, String, String, Option<String>, Option<String>);
    let msgs = |db: &Connection, sess: Option<&str>| -> Vec<MsgRow> {
        let mut st = db
            .prepare(
                "SELECT id, session, role, parent_id, turn_id FROM messages
                 WHERE pilot = 'claude-code' AND (?1 IS NULL OR session = ?1)
                 ORDER BY ordinal",
            )
            .unwrap();
        st.query_map(params![sess], |r| -> rusqlite::Result<MsgRow> {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    };
    let link = |db: &Connection, reply: &str| -> (String, String) {
        db.query_row(
            "SELECT kind, coalesce(lower(hex(owner)), '') FROM trace_links WHERE reply = ?",
            params![reply],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    };
    let attach_link = |db: &Connection, src: &rusqlite::types::Value| -> (String, String) {
        db.query_row(
            "SELECT kind, coalesce(lower(hex(owner)), '') FROM trace_links
             WHERE source = ? AND reply IS NULL",
            params![src],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    };
    let count_kind = |db: &Connection, src: &rusqlite::types::Value, kind: &str| -> i64 {
        db.query_row(
            "SELECT COUNT(*) FROM trace_links WHERE source = ? AND kind = ?",
            params![src, kind],
            |r| r.get(0),
        )
        .unwrap()
    };
    let source_of = |db: &Connection, reply: &str| -> rusqlite::types::Value {
        db.query_row(
            "SELECT source FROM trace_links WHERE reply = ?",
            params![reply],
            |r| r.get(0),
        )
        .unwrap()
    };
    let append_only = |path: &Path, rows: &[Value]| -> String {
        let before = fs::read(path).unwrap();
        append(path, rows);
        let after = fs::read(path).unwrap();
        assert!(after.len() > before.len());
        assert_eq!(&after[..before.len()], before.as_slice());
        String::from_utf8(after[before.len()..].to_vec()).unwrap()
    };

    let s = Sandbox::new("append-sidechain-reclassify");
    let ctrl = s.claude("ctrl");
    let subj = s.claude("subj");

    // Independent normal control source: ordinary attachment chain with no sidechain redeclaration.
    append(
        &ctrl,
        &[
            claude_node(&s, "ctrl", "cu0", "user", ""),
            claude_node(&s, "ctrl", "cs0", "attachment", "cu0"),
            claude_node(&s, "ctrl", "ca0", "assistant", "cu0"),
            claude_node(&s, "ctrl", "cu1", "user", "cs0"),
            claude_node(&s, "ctrl", "ca1", "assistant", "cu1"),
        ],
    );
    s.sync();
    let (ctrl_sess, cu0, ca0, cu1, ca1, ctrl_src) = {
        let db = s.db();
        let r = msgs(&db, None);
        assert_eq!(r.len(), 4);
        assert!(r.iter().all(|x| x.1 == r[0].1));
        assert_eq!(r[1].2, "assistant");
        assert_eq!(r[1].3.as_deref(), Some(r[0].0.as_str()));
        assert_eq!(r[1].4.as_deref(), Some(r[0].0.as_str()));
        assert_eq!(r[3].2, "assistant");
        assert_eq!(r[3].3.as_deref(), Some(r[2].0.as_str()));
        assert_eq!(r[3].4.as_deref(), Some(r[2].0.as_str()));
        let src = source_of(&db, &r[0].0);
        (
            r[0].1.clone(),
            r[0].0.clone(),
            r[1].0.clone(),
            r[2].0.clone(),
            r[3].0.clone(),
            src,
        )
    };

    // Subject source: first declare s0 as ordinary attachment under u0, with u1 -> a1 under s0.
    append(
        &subj,
        &[
            claude_node(&s, "subj", "u0", "user", ""),
            claude_node(&s, "subj", "s0", "attachment", "u0"),
            claude_node(&s, "subj", "a0", "assistant", "u0"),
            claude_node(&s, "subj", "u1", "user", "s0"),
            claude_node(&s, "subj", "a1", "assistant", "u1"),
        ],
    );
    s.sync();
    let (subj_sess, u0, a0, u1, a1, subj_src) = {
        let db = s.db();
        let r: Vec<MsgRow> = msgs(&db, None)
            .into_iter()
            .filter(|x| x.1 != ctrl_sess)
            .collect();
        assert_eq!(r.len(), 4);
        assert!(r.iter().all(|x| x.1 == r[0].1));
        assert_eq!(r[1].2, "assistant");
        assert_eq!(r[1].3.as_deref(), Some(r[0].0.as_str()));
        assert_eq!(r[1].4.as_deref(), Some(r[0].0.as_str()));
        assert_eq!(r[3].2, "assistant");
        assert_eq!(r[3].3.as_deref(), Some(r[2].0.as_str()));
        assert_eq!(r[3].4.as_deref(), Some(r[2].0.as_str()));
        let src = source_of(&db, &r[0].0);
        assert_ne!(src, ctrl_src);
        assert_eq!(attach_link(&db, &src), ("prompt".into(), r[0].0.clone()));
        assert_eq!(link(&db, &r[2].0), ("prompt".into(), r[2].0.clone()));
        assert_eq!(link(&db, &r[3].0), ("prompt".into(), r[2].0.clone()));
        (
            r[0].1.clone(),
            r[0].0.clone(),
            r[1].0.clone(),
            r[2].0.clone(),
            r[3].0.clone(),
            src,
        )
    };
    let t1 = s.turns();
    assert_eq!(t1.as_array().unwrap().len(), 4);
    let t1s = t1.to_string();
    for tok in [
        "ctrlcu0", "ctrlca0", "ctrlcu1", "ctrlca1", "subju0", "subja0", "subju1", "subja1",
    ] {
        assert!(t1s.contains(tok), "missing {tok} before sidechain append");
    }

    // Forward-only append (preserving all prior bytes, never rewriting in place): same uuid s0 with explicit isSidechain=true.
    assert!(!fs::read_to_string(&subj).unwrap().contains("isSidechain"));
    let mut s0_child = claude_node(&s, "subj", "s0", "attachment", "u0");
    s0_child["isSidechain"] = json!(true);
    let tail = append_only(&subj, &[s0_child]);
    let parsed_tail: Value = serde_json::from_str(tail.trim()).unwrap();
    assert_eq!(parsed_tail["uuid"], "s0");
    assert_eq!(parsed_tail["isSidechain"], true);
    assert_eq!(fs::read_to_string(&subj).unwrap().lines().count(), 6);
    s.sync();

    {
        let db = s.db();
        let sr = msgs(&db, Some(&subj_sess));
        assert_eq!(
            sr.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(),
            vec![u0.as_str(), a0.as_str()]
        );
        assert_eq!(sr[1].3.as_deref(), Some(u0.as_str()));
        assert_eq!(sr[1].4.as_deref(), Some(u0.as_str()));
        assert_eq!(attach_link(&db, &subj_src), ("child".into(), String::new()));
        assert_eq!(link(&db, &u1), ("child".into(), String::new()));
        assert_eq!(link(&db, &a1), ("child".into(), String::new()));
        assert_eq!(link(&db, &u0), ("prompt".into(), u0.clone()));
        assert_eq!(link(&db, &a0), ("prompt".into(), u0.clone()));
        assert_eq!(count_kind(&db, &subj_src, "child"), 3);
        assert_eq!(count_kind(&db, &subj_src, "ambiguous"), 0);

        let cr = msgs(&db, Some(&ctrl_sess));
        assert_eq!(
            cr.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(),
            vec![cu0.as_str(), ca0.as_str(), cu1.as_str(), ca1.as_str()]
        );
        assert_eq!(attach_link(&db, &ctrl_src), ("prompt".into(), cu0.clone()));
        assert_eq!(count_kind(&db, &ctrl_src, "prompt"), 5);
        assert_eq!(count_kind(&db, &ctrl_src, "child"), 0);
        assert_eq!(count_kind(&db, &ctrl_src, "ambiguous"), 0);
    }
    let t2 = s.turns();
    assert_eq!(t2.as_array().unwrap().len(), 3);
    let t2s = t2.to_string();
    for tok in ["ctrlcu0", "ctrlca0", "ctrlcu1", "ctrlca1", "subju0", "subja0"] {
        assert!(t2s.contains(tok), "missing {tok} after sidechain append");
    }
    assert!(!t2s.contains("subju1") && !t2s.contains("subja1"));

    // Followup implicit assistant (no parentUuid): must not attach to u1 (attaches to u0); normal control attaches to cu1.
    let mut imp = claude_node(&s, "subj", "i0", "assistant", "");
    imp["timestamp"] = json!("2026-12-09T05:56:00.000Z");
    let mut ctrl_imp = claude_node(&s, "ctrl", "ci0", "assistant", "");
    ctrl_imp["timestamp"] = json!("2026-12-09T05:56:00.000Z");
    let _ = append_only(&subj, &[imp]);
    let _ = append_only(&ctrl, &[ctrl_imp]);
    s.sync();

    {
        let db = s.db();
        let sr = msgs(&db, Some(&subj_sess));
        assert_eq!(sr.len(), 3);
        assert_eq!(sr[0].0, u0);
        assert_eq!(sr[1].0, a0);
        let i0 = &sr[2];
        assert_ne!(i0.0, u1);
        assert_ne!(i0.0, a1);
        assert_eq!(i0.2, "assistant");
        assert_ne!(i0.3.as_deref(), Some(u1.as_str()));
        assert_ne!(i0.4.as_deref(), Some(u1.as_str()));
        assert_eq!(i0.3.as_deref(), Some(u0.as_str()));
        assert_eq!(i0.4.as_deref(), Some(u0.as_str()));
        assert_eq!(link(&db, &i0.0), ("prompt".into(), u0.clone()));
        assert_eq!(count_kind(&db, &subj_src, "child"), 3);
        assert_eq!(count_kind(&db, &subj_src, "ambiguous"), 0);

        let cr = msgs(&db, Some(&ctrl_sess));
        assert_eq!(cr.len(), 5);
        assert_eq!(
            cr[..4].iter().map(|x| x.0.as_str()).collect::<Vec<_>>(),
            vec![cu0.as_str(), ca0.as_str(), cu1.as_str(), ca1.as_str()]
        );
        let ci0 = &cr[4];
        assert_eq!(ci0.2, "assistant");
        assert_eq!(ci0.3.as_deref(), Some(cu1.as_str()));
        assert_eq!(ci0.4.as_deref(), Some(cu1.as_str()));
        assert_eq!(link(&db, &ci0.0), ("prompt".into(), cu1.clone()));
        assert_eq!(count_kind(&db, &ctrl_src, "prompt"), 6);
        assert_eq!(count_kind(&db, &ctrl_src, "child"), 0);
        assert_eq!(count_kind(&db, &ctrl_src, "ambiguous"), 0);
    }
    let t3 = s.turns();
    let t3_items = t3.as_array().unwrap();
    assert_eq!(t3_items.len(), 3);
    let t3s = t3.to_string();
    assert!(!t3s.contains("subju1") && !t3s.contains("subja1"));
    assert!(t3_items.iter().any(|t| {
        let txt = t.to_string();
        txt.contains("subju0") && txt.contains("subji0")
    }));
    assert!(t3_items.iter().any(|t| {
        let txt = t.to_string();
        txt.contains("ctrlcu1") && txt.contains("ctrlci0")
    }));
}

#[test]
fn claude_uuid_return_replay_conflict_and_recovery() {
    let s = Sandbox::new("uuid-return-conflict");
    let other = s.home.join("elsewhere");
    fs::create_dir_all(&other).unwrap();
    let msg = |file: &str, uuid: &str, kind: &str, parent: &str, cwd: &Path, body: &str| {
        let mut v = claude_node(&s, file, uuid, kind, parent);
        v["cwd"] = json!(cwd);
        v["message"]["content"] = json!(body);
        v
    };
    append(&s.claude("pos"), &[
        msg("pos", "u1", "user", "", &s.root, "body-ok-original"),
        msg("pos", "b1", "user", "", &other, "body-ok-foreign"),
        msg("pos", "u1", "user", "", &s.root, "body-ok-original"),
        msg("pos", "r1", "assistant", "u1", &s.root, "body-ok-reply"),
    ]);
    append(&s.claude("exp"), &[
        msg("exp", "u2", "user", "", &s.root, "body-exp-original"),
        msg("exp", "b2", "user", "", &other, "body-exp-foreign"),
        msg("exp", "u2", "user", "", &s.root, "body-exp-diverged"),
        msg("exp", "r2", "assistant", "u2", &s.root, "body-exp-reply"),
        msg("exp", "u3", "user", "", &s.root, "body-next-prompt"),
        msg("exp", "r3", "assistant", "u3", &s.root, "body-next-reply"),
    ]);
    append(&s.claude("imp"), &[
        msg("imp", "u4", "user", "", &s.root, "body-imp-original"),
        msg("imp", "b4", "user", "", &other, "body-imp-foreign"),
        msg("imp", "u4", "user", "", &s.root, "body-imp-diverged"),
        msg("imp", "r4", "assistant", "", &s.root, "body-imp-reply"),
    ]);
    s.sync();
    let turns: Vec<String> = s.turns().as_array().unwrap().iter().map(|t| t.to_string()).collect();
    let db = s.db();
    let norm = |c: &str| format!("CASE typeof(\"{c}\") WHEN 'blob' THEN lower(hex(\"{c}\")) ELSE coalesce(CAST(\"{c}\" AS TEXT),'') END");
    let tables: Vec<String> = {
        let mut st = db.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' AND coalesce(sql,'') NOT LIKE 'CREATE VIRTUAL TABLE%'").unwrap();
        let out = st.query_map(params![], |r| r.get::<_, String>(0)).unwrap().map(Result::unwrap).collect();
        out
    };
    let query = tables.into_iter().find_map(|t| {
        let mut ci = db.prepare(&format!("PRAGMA table_info(\"{t}\")")).unwrap();
        let cols: Vec<(String, i64)> = ci.query_map(params![], |r| Ok((r.get::<_, String>(1)?, r.get::<_, i64>(5)?))).unwrap().map(Result::unwrap).collect();
        if !cols.iter().any(|(c, _)| c == "parent_id") { return None; }
        let id_col = cols.iter().find(|(c, _)| c == "id").or_else(|| cols.iter().find(|(_, pk)| *pk == 1))?.0.as_str();
        let pred = cols.iter().map(|(c, _)| format!("instr(coalesce(CAST(\"{c}\" AS TEXT),''),?1)>0")).collect::<Vec<_>>().join(" OR ");
        let hit: i64 = db.query_row(&format!("SELECT count(*) FROM \"{t}\" WHERE {pred}"), params!["body-ok-original"], |r| r.get::<_, i64>(0)).unwrap();
        (hit > 0).then(|| format!("SELECT {},{} FROM \"{t}\" WHERE {pred}", norm(id_col), norm("parent_id")))
    }).expect("archive table with parent_id");
    let rows = |needle: &str| -> Vec<(String, String)> {
        let mut st = db.prepare(&query).unwrap();
        let out = st.query_map(params![needle], |r| {
            Ok((r.get::<_, String>(0)?.to_ascii_lowercase(), r.get::<_, String>(1)?.to_ascii_lowercase()))
        }).unwrap().map(Result::unwrap).collect();
        out
    };
    for foreign in ["body-ok-foreign", "body-exp-foreign", "body-imp-foreign"] {
        assert!(rows(foreign).is_empty() && !turns.iter().any(|t| t.contains(foreign)), "foreign leaked: {foreign}");
    }
    for (prompt, reply) in [("body-ok-original", "body-ok-reply"), ("body-next-prompt", "body-next-reply")] {
        let (p, r) = (rows(prompt), rows(reply));
        assert_eq!((p.len(), r.len()), (1, 1), "{prompt}/{reply}");
        assert!(!p[0].0.is_empty() && r[0].1 == p[0].0, "{reply} -> {prompt}");
        assert!(turns.iter().any(|t| t.contains(prompt) && t.contains(reply)), "missing turn {prompt}/{reply}");
    }
    for (orig, div, rep) in [
        ("body-exp-original", "body-exp-diverged", "body-exp-reply"),
        ("body-imp-original", "body-imp-diverged", "body-imp-reply"),
    ] {
        let (p, r) = (rows(orig), rows(rep));
        let div_ids: Vec<String> = rows(div).into_iter().map(|(id, _)| id).collect();
        assert_eq!((p.len(), r.len()), (1, 1), "{orig}/{rep}");
        assert!(!p[0].0.is_empty() && r[0].1 != p[0].0, "{rep} misattributed to {orig}");
        assert!(r[0].1.is_empty() || div_ids.contains(&r[0].1), "{rep} parent {:?}", r[0].1);
        assert!(!turns.iter().any(|t| t.contains(orig) && t.contains(rep)), "bad turn {orig}/{rep}");
    }
}


#[test]
fn preview_archive_guard_edges() {
    let s = Sandbox::new("guard-future-ver");
    let _ = s.rollout();
    s.sync();
    {
        let db = s.db();
        // 37 stores private capture state. The next unknown version must still fail closed.
        db.execute_batch("PRAGMA user_version = 38;").unwrap();
    }
    let out = s.command(&["trace", "sync"]).output().unwrap();
    assert!(!out.status.success());
    {
        let db = s.db();
        let ver: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(ver, 38);
        db.execute_batch("DROP TABLE IF EXISTS trace_links; CREATE TABLE trace_links(x TEXT);")
            .unwrap();
    }
    let out = s.command(&["trace", "sync"]).output().unwrap();
    assert!(!out.status.success());
    {
        let db = s.db();
        let ver: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        let has_x: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('trace_links') WHERE name='x')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ver, 38);
        assert!(has_x);
    }
}

#[test]
fn catchup_intersects_bounds_pilots_topic_and_blind_without_spilling_context(){
    let s=Sandbox::new("intersection");
    append(&s.rollout(),&[start("scope"),response("q","user","I need a plan for today."),response("a","assistant","BronzeBirch answer")]);
    s.sync();
    let ts:String=s.db().query_row("SELECT at FROM messages WHERE role='user'",[],|r|r.get(0)).unwrap();
    let q=|filter:&[&str]|{
        let mut args=vec!["catchup","--json","--topic","bronzebirch"];
        args.extend(filter);
        serde_json::from_str::<Value>(&s.run(&args)).unwrap()["turns"].clone()
    };
    assert_eq!(q(&["--since",&ts,"--pilot","antigravity,codex"]).as_array().unwrap().len(),1);
    assert_eq!(q(&["--before",&ts]),json!([]));
    assert_eq!(q(&["--pilot","antigravity,claude-code"]),json!([]));
    assert_eq!(q(&["--blind"]),json!([]));
    let blind=s.run(&["catchup","--blind","--topic","plan"]);
    assert!(blind.contains("plan") && !blind.contains("BronzeBirch"));
    for flag in ["0h","2w","-3m","18446744073709551615d","garbage"]{
        assert!(!s.command(&["catchup","--since",flag]).output().unwrap().status.success());
    }
    assert!(!s.command(&["catchup","--pilot","codex,"]).output().unwrap().status.success());
    assert!(s.run(&["catchup","--since","2h","--json"]).contains("since"));
}

#[test]
fn independent_judgment_is_required_and_bound_to_artifact_and_archive(){
    use std::process::Stdio;
    let s=Sandbox::new("blind-seal");
    append(&s.rollout(),&[start("check"),response("q","user","Check cobalt"),response("a","assistant","peerlabel")]);
    s.sync();
    fs::write(s.root.join("design.md"),"v0").unwrap();
    let open=||{
        let r=s.run(&["handoff","open","--topic","cobalt","--focus","speed","--artifact","design.md"]);
        assert!(r.contains("Check cobalt") && !r.contains("peerlabel"));
        serde_json::from_str::<Value>(&r).unwrap()["ticket"].as_str().unwrap().to_string()
    };
    let compare=|id:&str,judgment:&str|{
        let mut c=s.command(&["handoff","compare",id]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        c.stdin.take().unwrap().write_all(judgment.as_bytes()).unwrap();
        let p=c.wait_with_output().unwrap();
        if !p.status.success(){assert!(p.stdout.is_empty());}
        String::from_utf8(p.stdout).unwrap()
    };
    let id=open();
    assert!(compare(&id," ").is_empty());
    assert!(compare(&id,"My cited view").contains("peerlabel"));
    assert!(compare(&id,"revised").is_empty());
    let id=open();
    fs::write(s.root.join("design.md"),"v1").unwrap();
    assert!(compare(&id,"opinion").is_empty());
    let id=open();
    s.db().execute("UPDATE messages SET body='new' WHERE role='assistant'",[]).unwrap();
    assert!(compare(&id,"opinion").is_empty());
}

#[test]
fn memory_hints_expire_and_refresh_without_syncing_native_files(){
    let s=Sandbox::new("shared-memory");
    let home=s.root.join("self/memory");
    fs::create_dir_all(&home).unwrap();
    let path=home.join("leaf.md");
    fs::write(&path,"cyan limit twelve").unwrap();
    let old:Value=serde_json::from_str(&s.run(&["memory","--resolve","leaf.md"])).unwrap();
    assert_eq!(old["state"],"active");
    s.run(&["index"]);
    let stamp=path.metadata().unwrap().modified().unwrap();
    fs::write(&path,"cyan limit twenty").unwrap();
    fs::File::options().write(true).open(&path).unwrap().set_modified(stamp).unwrap();
    assert!(!s.run(&["search","cyan"]).contains("twelve"));
    let now=s.run(&["memory","--resolve","leaf.md","--expect",old["sha256_lf"].as_str().unwrap()]);
    assert!(now.contains("changed") && now.contains("twenty"));
    for fm in ["status: RETIRED","scope: turn","expires: 2001-03-04","status: pending","status: withdrawn"] {
        fs::write(&path,format!("---\n{fm}\n---\ncyan previous")).unwrap();
        s.run(&["index","--full"]);
        assert!(s.run(&["memory","--resolve","leaf.md"]).contains("unavailable"));
        assert!(!s.run(&["search","cyan"]).contains("previous"));
        assert!(s.run(&["search","cyan","--history"]).contains("previous"));
    }
    assert!(s.run(&["memory","--resolve","../other.md"]).contains("unavailable"));
    for (text,expected) in [("这次用红色","turn"),("这个项目用红色","project"),("这次以后","clarify"),("以后都用红色","future"),("以后这个项目","clarify")]{
        let r:Value=serde_json::from_str(&s.run(&["memory","--classify",text])).unwrap();
        assert_eq!(r["suggestion"],expected);
        assert_eq!(r["saved"],false);
    }
}

#[test]
fn preserve_decision_without_replacing_progress_or_reactivating_history(){
    let s=Sandbox::new("growth");
    let d=s.root.join("self/records");
    fs::create_dir_all(&d).unwrap();
    for i in 0..36{
        fs::write(d.join(format!("progress-{i}.md")),format!("---\nkind: note\n---\n## Update\nsilverhill progress {i}")).unwrap();
    }
    let chosen=d.join("permit.md");
    let body=format!("---\nkind: decision\nchosen: plan\n---\n## Current\nsilverhill 12\n{}更正为 24 只适用于试点\n{}business as usual", "unrelated progress\n".repeat(50),"unrelated progress\n".repeat(50));
    fs::write(&chosen,&body).unwrap();
    s.run(&["index"]);
    let query=|q:&str|serde_json::from_str::<Value>(&s.run(&["search",q,"--json"])).unwrap()["rows"].clone();
    let plain=query("silverhill");
    assert_eq!(plain[0]["kind"],"note");
    assert!(plain.to_string().contains("permit.md"));
    let unrestricted:Value=serde_json::from_str(&s.run(&["search","silverhill","--history","--json"])).unwrap();
    let added:Value=serde_json::from_str(&s.run(&["search","silverhill","--view","more","--json"])).unwrap();
    assert_eq!(unrestricted["rows"][7]["file"],added["rows"][0]["file"]);
    assert!(!query("silverhill progress").to_string().contains("permit.md"));
    let hit=query("silverhill最后是怎么定的？");
    assert_eq!(hit[0]["kind"],"record");
    assert!(hit.to_string().contains("更正为 24"));
    assert!(query("What did we decide about silverhill?")[0]["file"]=="self/records/permit.md");
    fs::write(&chosen,body.replace("kind: decision","kind: decision\nstatus: superseded")).unwrap();
    s.run(&["index"]);
    assert!(!query("silverhill").to_string().contains("permit.md"));
    assert!(!query("silverhill最后怎么定的").to_string().contains("permit.md"));
}

#[test]
fn recheck_is_read_only_and_explicit_about_changed_context(){
    let s=Sandbox::new("recheck");
    let file=s.root.join("checks.json");
    let data=json!({"context":"a","cases":[{"id":"unseen","query":"ghostplant","expect":null,"review_on":"2099-11-01"}]});
    fs::write(&file,data.to_string()).unwrap();
    s.run(&["index"]);
    assert!(s.run(&["review","--recheck","checks.json","--context","a"]).contains("keep"));
    let rerun=s.command(&["review","--recheck","checks.json","--context","b"]).output().unwrap();
    assert_eq!(rerun.status.code(),Some(1));
    assert!(String::from_utf8(rerun.stdout).unwrap().contains("review applicability"));
    assert_eq!(fs::read_to_string(file).unwrap(),data.to_string());
}

#[test]
fn a_short_choice_can_find_its_topic_but_cannot_import_a_hidden_option(){
    let s=Sandbox::new("choice-topic");
    let path=s.rollout();
    append(&path,&[start("one"),response("i","user","Which options?"),response("a","assistant","firvalley: A hot, B cold")]);
    let mut second=vec![start("two"),response("j","user","A"),response("b","assistant","recorded")];
    for row in &mut second {row["timestamp"]=json!("2026-12-10T05:55:00Z");}
    append(&path,&second);
    s.sync();
    let first=s.run(&["catchup","--topic","firvalley","--json"]);
    let result:Value=serde_json::from_str(&first).unwrap();
    assert_eq!(result["turns"][0]["message"]["text"],"A");
    assert_eq!(result["turns"][0]["topic_match"],"preceding_context");
    assert!(!s.run(&["catchup","--topic","firvalley","--since","2026-12-10T05:55:00Z"]).contains("recorded"));
    assert!(s.run(&["catchup","--topic","firvalley","--blind"]).trim().is_empty());
    assert!(!s.command(&["handoff","open","--topic","firvalley","--focus","plan"]).output().unwrap().status.success());
}

#[test]
fn bound_review_keeps_short_withdrawal_and_blocks_other_retrieval(){
    use std::process::Stdio;
    let s=Sandbox::new("bounded");
    let path=s.rollout();
    append(&path,&[start("first"),response("q","user","Brookglow agreed"),response("a","assistant","classifiedpeer")]);
    s.sync();
    let focus="核查范围".repeat(60);
    let too_long=format!("{focus}外");
    let rejected=s.command(&["handoff","open","--topic","brookglow","--focus",&too_long]).output().unwrap();
    assert!(!rejected.status.success() && String::from_utf8_lossy(&rejected.stderr).contains("240 characters"));
    let open=||serde_json::from_str::<Value>(&s.run(&["handoff","open","--topic","brookglow","--focus",&focus])).unwrap();
    let original=open();
    assert_eq!(original["focus"],focus);
    let id=original["ticket"].as_str().unwrap();
    let mut waiting=s.command(&["handoff","compare",id]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(250));
    append(&path,&[start("second"),response("w","user","撤回，先不要动"),response("r","assistant","classifiedpeer later")]);
    s.sync();
    waiting.stdin.take().unwrap().write_all(b"initial position").unwrap();
    let result=waiting.wait_with_output().unwrap();
    assert!(!result.status.success() && result.stdout.is_empty());
    let now=open();
    assert!(now.to_string().contains("撤回") && !now.to_string().contains("classifiedpeer"));
    let id=now["ticket"].as_str().unwrap();
    let bound=|args:&[&str]|{
        let mut c=s.command(args);
        c.env("ENTRYPLUG_BLIND_TICKET",id);
        c
    };
    for args in [&["search","classifiedpeer"][..],&["memory"],&["review"],&["catchup","--full"],&["handoff","compare","other"]]{
        let out=bound(args).output().unwrap();
        assert!(!out.status.success() && out.stdout.is_empty());
    }
    let mut server=bound(&["mcp"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut pipe=server.stdin.take().unwrap();
    for name in ["search","memory","catchup"]{
        writeln!(pipe,"{}",json!({"jsonrpc":"2.0","id":name,"method":"tools/call","params":{"name":name,"arguments":{}}})).unwrap();
    }
    drop(pipe);
    let bytes=String::from_utf8(server.wait_with_output().unwrap().stdout).unwrap();
    let responses:Vec<Value>=bytes.lines().map(|s|serde_json::from_str(s).unwrap()).collect();
    assert_eq!(responses.len(),3);
    assert_eq!(responses[0]["result"]["isError"],true);
    assert_eq!(responses[1]["result"]["isError"],true);
    assert!(bytes.contains("撤回") && !bytes.contains("classifiedpeer"));
    assert!(s.run(&["catchup"]).contains("classifiedpeer"));
}

#[test]
fn commit_change_rejects_compare_even_with_packed_refs(){
    use std::process::Stdio;
    let s=Sandbox::new("git-bind");
    let git=|args:&[&str]|{
        assert!(Command::new("git").current_dir(&s.root)
            .env("HOME",&s.home).env("USERPROFILE",&s.home).env("GIT_CONFIG_NOSYSTEM","1")
            .args(["-c","user.name=Test","-c","user.email=test@example.invalid","-c","commit.gpgSign=false"])
            .args(args).output().unwrap().status.success());
    };
    git(&["init","--quiet"]);git(&["commit","--allow-empty","-m","base"]);git(&["pack-refs","--all"]);
    append(&s.rollout(),&[start("git"),response("q","user","Test cobalt"),response("a","assistant","provisional")]);
    s.sync();
    let v:Value=serde_json::from_str(&s.run(&["handoff","open","--topic","cobalt","--focus","git"])).unwrap();
    assert!(v["context"]["revision"].as_str().unwrap().len()>=40);
    git(&["commit","--allow-empty","-m","change"]);
    let mut cli=s.command(&["handoff","compare",v["ticket"].as_str().unwrap()]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    cli.stdin.take().unwrap().write_all(b"judgment").unwrap();
    let result=cli.wait_with_output().unwrap();
    assert!(!result.status.success() && result.stdout.is_empty());
}

#[test]
fn directory_retirement_is_consistent_across_search_and_pointers(){
    let s=Sandbox::new("retirement");
    for key in ["Retired/leaf.md","a/Memory.md"]{
        let f=s.root.join("self/memory").join(key);
        fs::create_dir_all(f.parent().unwrap()).unwrap();
        fs::write(&f,"indigopine").unwrap();
        assert!(s.run(&["memory","--resolve",key]).contains("unavailable"));
    }
    s.run(&["index"]);
    let status:Value=serde_json::from_str(&s.run(&["memory","--pointers"])).unwrap();
    assert_eq!(status["active"],0);
    assert!(!s.run(&["search","indigopine"]).contains("indigopine"));
}

#[test]
fn approval_then_withdrawal_is_visible_without_an_unrelated_topic_or_peer_text(){
    let s=Sandbox::new("revoke");
    let path=s.rollout();
    for (id,body) in [("a","Bluekestrel release plan"),("follow","你也可以再核对一下时间。"),("b","选 B，批准。"),("c","刚才不算，先撤回。"),("d","Amberotter 撤回之前的安排")]{
        append(&path,&[start(id),response(id,"user",body),response(&format!("{id}r"),"assistant","private-peer-answer")]);
    }
    s.sync();
    for extra in [vec![],vec!["--blind"]]{
        let mut args=vec!["catchup","--json","--topic","bluekestrel"];
        args.extend(&extra);
        let raw=s.run(&args);
        let v:Value=serde_json::from_str(&raw).unwrap();
        assert_eq!(v["turns"][0]["message"]["text"],"刚才不算，先撤回。");
        assert_eq!(v["turns"].as_array().unwrap().len(),4);
        assert!(raw.contains("你也可以再核对一下时间"));
        assert!(!raw.contains("Amberotter"));
        if !extra.is_empty(){assert!(!raw.contains("private-peer-answer"));}
    }
    let packet=s.run(&["handoff","open","--topic","Bluekestrel","--focus","scope"]);
    assert!(packet.contains("撤回") && packet.contains("context_note") && !packet.contains("private-peer-answer"));
}

#[test]
fn a_final_reply_has_its_own_window_and_no_early_or_blind_visibility(){
    let s=Sandbox::new("later");
    let mut reply=response("reply","assistant","lateranswer");
    reply["timestamp"]=json!("2026-12-12T10:11:00.000Z");
    append(&s.rollout(),&[start("query"),response("q","user","Orchard early question"),reply]);
    s.sync();
    let start="2026-12-11";
    let result=s.run(&["catchup","--json","--since",start,"--topic","Orchard"]);
    assert!(result.contains("lateranswer") && result.contains("prompt_outside_window"));
    assert!(!result.contains("early question"));
    assert!(!s.run(&["catchup","--json","--before",start]).contains("lateranswer"));
    assert!(!s.run(&["catchup","--json","--since",start,"--blind"]).contains("lateranswer"));
}

#[test]
fn quoted_text_is_neither_approval_nor_an_automation_trigger(){
    let s=Sandbox::new("quoted");
    append(&s.rollout(),&[start("one"),response("q","user","> Quoted phrase"),response("a","assistant","Real reply")]);
    s.sync();
    assert_eq!(count(&s,"SELECT COUNT(*) FROM messages WHERE role='assistant' AND kind='final'"),1);
    assert_eq!(count(&s,"SELECT COUNT(*) FROM messages WHERE role='user'"),0);
    for phrase in ["他说\"以后照做\"","不用记，以后再说","按之前来","本次之后用英文","do not always use red"]{
        assert!(s.run(&["memory","--classify",phrase]).contains("clarify"));
    }
}

#[test]
fn active_memory_and_readable_expiry_are_visible_together(){
    {
        let s=Sandbox::new("read-expiry");
        let d=s.root.join("self/memory");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("old.md"),"---\nstatus: withdrawn\n---\ndiscontinuedidea").unwrap();
        fs::write(d.join("live.md"),"---\nscope: project\nexpires: 2099-12-01\n---\nfreshidea").unwrap();
        s.run(&["index"]);
        assert!(!s.run(&["search","discontinuedidea"]).contains("old.md"));
        assert!(!fs::read_to_string(s.root.join("index.md")).unwrap().contains("old.md"));
        let data:Value=serde_json::from_str(&s.run(&["memory","--resolve","live.md"])).unwrap();
        assert_eq!(data["expires"],"2099-12-01");
        assert_eq!(data["scope"],"project");
    }
}

#[test]
fn recheck_pins_evidence_and_detects_a_reversal_or_incoming_amendment(){
    let s=Sandbox::new("changes");
    let dir=s.root.join("self/records");
    fs::create_dir_all(&dir).unwrap();
    let input=dir.join("original.md");
    let original="---\nkind: decision\n---\n## Rule\nBirchgate can proceed.";
    fs::write(&input,original).unwrap();
    s.run(&["index"]);
    let mut checks=json!({"context":"v","cases":[{"id":"a","query":"Birchgate","expect":"self/records/original.md","review_on":"2099-12-01"}]});
    let check=|case:&Value,rc:i32|{
        fs::write(s.root.join("checks.json"),case.to_string()).unwrap();
        let out=s.command(&["review","--recheck","checks.json","--context","v"]).output().unwrap();
        assert_eq!(out.status.code(),Some(rc));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["cases"][0].clone()
    };
    let first=check(&checks,1);
    assert_eq!(first["evidence"],"unverified");
    checks["cases"][0]["expect_sha256"]=first["evidence_sha256"].clone();
    assert_eq!(check(&checks,0)["action"],"keep");
    fs::write(&input,original.replace("can","cannot")).unwrap();
    s.run(&["index"]);
    assert_eq!(check(&checks,1)["evidence"],"changed");
    fs::write(&input,original).unwrap();
    fs::write(dir.join("followup.md"),"---\nkind: decision\namends: original.md\n---\n## Later\nFine print").unwrap();
    s.run(&["index"]);
    assert_eq!(check(&checks,1)["evidence"],"review status");
}
