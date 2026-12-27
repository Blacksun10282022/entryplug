//! A stop in an unrelated client may be the first importer. All clients,
//! app databases, archives and test projects below live in a synthetic home.
mod support;

use rusqlite::{params,Connection};
use serde_json::{json,Value};
use std::{fs,io::Write,path::{Path,PathBuf},process::{Command,Stdio}};

const AT:&str="2026-09-12T04:20:00Z";
struct Lab {home:PathBuf,root:PathBuf}
impl Lab {
    fn new()->Self {
        let home=support::temp_dir().join(format!("capture-{}-{}",std::process::id(),chrono::Utc::now().timestamp_nanos_opt().unwrap()));
        let root=home.join("demo");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("plug.yaml"),"shape_version: 2\nlanguage: English\nlogs: logs\n").unwrap();
        Self{home,root}
    }
    fn cmd(&self,args:&[&str])->Command {
        let mut cmd=Command::new(env!("CARGO_BIN_EXE_plug"));
        cmd.current_dir(&self.root).arg("--root").arg(&self.root).args(args)
            .env("HOME",&self.home).env("USERPROFILE",&self.home)
            .env("CODEX_HOME",self.home.join(".codex")).env("CLAUDE_CONFIG_DIR",self.home.join(".claude"))
            .env_remove("PLUG_ROOT").env_remove("PLUG_TRACE_SOURCES").env_remove("ENTRYPLUG_BLIND_TICKET");
        cmd
    }
    fn run(&self,args:&[&str])->String {
        let out=self.cmd(args).output().unwrap();
        assert!(out.status.success(),"{}",String::from_utf8_lossy(&out.stderr));
        assert!(!String::from_utf8_lossy(&out.stderr).contains("Omitted"));
        let text=String::from_utf8(out.stdout).unwrap();
        assert!(!text.contains("Omitted"));
        text
    }
    fn sync(&self)->String {self.run(&["trace","sync"])}
    fn archive(&self)->PathBuf {self.root.join(".kb/archive-v3.sqlite")}
    fn db(&self)->Connection {Connection::open(self.archive()).unwrap()}
    fn count(&self,sql:&str)->usize {self.db().query_row(sql,[],|r|r.get(0)).unwrap()}
    fn meta(&self,id:&str)->Value {json!({"type":"session_meta","payload":{"id":id,"cwd":self.root}})}
    fn codex(&self,file:&str)->PathBuf {self.home.join(".codex/sessions").join(format!("{file}.jsonl"))}
    fn claude(&self,file:&str)->PathBuf {
        let slug=self.root.to_string_lossy().replace(['\\','/',':'],"-");
        self.home.join(".claude/projects").join(slug).join(format!("{file}.jsonl"))
    }
    fn node(&self,uuid:&str,parent:&str,role:&str,text:&str)->Value {
        json!({"type":role,"sessionId":"room","uuid":uuid,"parentUuid":parent,"timestamp":AT,"cwd":self.root,
            "message":{"role":role,"content":text,"stop_reason":"end_turn"}})
    }
    fn check(&self) {
        fn visit(dir:&Path) {
            for ent in fs::read_dir(dir).unwrap() {
                let p=ent.unwrap().path();
                if p.is_dir(){visit(&p);continue}
                let b=fs::read(&p).unwrap();
                for needle in ["Omitted","FakeCredential"] {
                    assert!(!b.windows(needle.len()).any(|w|w==needle.as_bytes()),"{needle} reached {p:?}");
                }
            }
        }
        visit(&self.root);
        assert_eq!(self.count("SELECT count(*) FROM messages WHERE body LIKE '%Isolated%'"),0);
        assert_eq!(self.count("SELECT count(*) FROM trace_isolated i LEFT JOIN messages m USING(id)
            WHERE m.id IS NULL OR m.body<>'' OR m.role<>'automation' OR m.kind<>'scope_break'"),0);
        assert_eq!(self.count("SELECT count(*) FROM trace_isolated JOIN trace_controls USING(id) WHERE paused"),0);
    }
}
impl Drop for Lab {fn drop(&mut self){let _=fs::remove_dir_all(&self.home);}}
fn append(path:&Path,rows:&[Value]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut f=fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
    for row in rows {writeln!(f,"{row}").unwrap();}
}
fn item(id:&str,role:&str,text:&str)->Value {
    json!({"type":"response_item","timestamp":AT,"payload":{"type":"message","role":role,"id":id,"text":text,"phase":"final_answer"}})
}
fn event(ty:&str,text:&str)->Value {json!({"type":"event_msg","timestamp":AT,"payload":{"type":ty,"message":text}})}
fn turn(id:&str)->Value {json!({"type":"turn_context","timestamp":AT,"payload":{"turn_id":id}})}

// Public callers must not decide another session's capture policy, even when
// the stream is split between a mirror event and its richer response item.
#[test]
fn other_stop_sync_replay_and_backfill_share_one_policy() {
    let s=Lab::new();
    let a=s.codex("one");
    append(&a,&[s.meta("room"),turn("t"),item("first","user","VisibleStart"),event("user_message","这次不用素体。IsolatedAsk")]);
    append(&s.codex("two"),&[s.meta("other"),item("open","user","VisibleOther")]);
    s.run(&["trace","sync","--dry-run"]);
    assert!(!s.archive().exists());
    let mut stop=s.cmd(&["gate","stop"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    writeln!(stop.stdin.take().unwrap(),"{}",json!({"hook_event_name":"Stop","cwd":s.root,"session_id":"other"})).unwrap();
    assert!(stop.wait_with_output().unwrap().status.success());
    assert!(s.archive().exists());
    append(&a,&[
        item("q","user","# Context from my IDE setup:\nfile\n## My request:\n这次不用素体。IsolatedAsk"),
        event("agent_message","IsolatedAnswer api_key=FakeCredential"),
        item("a","assistant","IsolatedAnswer api_key=FakeCredential"),event("task_complete",""),
        turn("next"),item("stop","user","这次不要记录。OmittedPrompt"),
        item("body","assistant","OmittedAnswer"),item("root","user","恢复素体"),item("still","assistant","OmittedAgain")]);
    s.sync();
    assert_eq!(s.count("SELECT count(*) FROM trace_isolated"),2);
    assert_eq!(s.count("SELECT count(*) FROM trace_isolated WHERE kind='final' AND status='complete'"),1);
    append(&s.codex("three"),&[s.meta("room"),turn("next-day"),item("more","user","OmittedRotation"),
        item("restore","user","恢复记录"),item("ok","assistant","VisibleRestored")]);
    s.sync();
    assert_eq!(s.count("SELECT count(*) FROM messages WHERE body LIKE 'Visible%'"),3);
    s.check();
    let before=fs::read(s.archive()).unwrap();
    s.run(&["trace","sync","--dry-run"]);
    assert_eq!(fs::read(s.archive()).unwrap(),before);
    s.db().execute("DELETE FROM trace_sources",[]).unwrap();
    assert!(s.sync().contains("0 turns"));
    s.check();
    let fresh=Lab::new();
    let result=fresh.cmd(&["trace","backfill","--from",s.root.to_str().unwrap()])
        .env("CODEX_HOME",s.home.join(".codex")).output().unwrap();
    assert!(result.status.success(),"{}",String::from_utf8_lossy(&result.stderr));
    assert_eq!(fresh.count("SELECT count(*) FROM trace_isolated"),2);
    assert_eq!(fresh.count("SELECT count(*) FROM messages WHERE body LIKE 'Visible%'"),3);
    fresh.check();
}

// Only file identity and item ids change. A replay on the other backend must
// retain the public prefix, avoid a duplicate private body and preserve a pause.
#[test]
fn codex_switches_between_projection_and_rollout_without_releasing_a_pause() {
    for projected_first in [true,false] {
        let s=Lab::new();
        let dir=s.home.join(".codex");
        fs::create_dir_all(&dir).unwrap();
        let state=Connection::open(dir.join("state_5.sqlite")).unwrap();
        state.execute("CREATE TABLE threads(id TEXT,rollout_path TEXT,cwd TEXT)",[]).unwrap();
        let f=s.codex("room");
        state.execute("INSERT INTO threads VALUES('room',?,?)",params![f.to_str(),s.root.to_str()]).unwrap();
        let db=Connection::open(dir.join("thread_history_1.sqlite")).unwrap();
        db.execute_batch("CREATE TABLE thread_turns(thread_id TEXT,turn_id TEXT,status TEXT);
            CREATE TABLE thread_items(thread_id TEXT,item_json TEXT,turn_id TEXT,rollout_ordinal INTEGER,
                created_at_ms INTEGER,item_id TEXT,item_type TEXT);
            INSERT INTO thread_turns VALUES('room','one','completed')").unwrap();
        let mut rows=vec![s.meta("room"),turn("one")];
        for (i,(role,text)) in [
            ("user","VisiblePrefix"),("user","这次不用素体"),("assistant","IsolatedProjection"),
            ("user","不要记录"),("assistant","OmittedProjection")].into_iter().enumerate() {
            let ty=if role=="user" {"userMessage"} else {"agentMessage"};
            let value=json!({"type":ty,"phase":"finalAnswer","text":text});
            db.execute("INSERT INTO thread_items VALUES('room',?,'one',?,1780000000000,?,?)",
                params![value.to_string(),i,format!("db-{i}"),ty]).unwrap();
            rows.push(item(&format!("raw-{i}"),role,text));
        }
        if !projected_first {append(&f,&rows);}
        s.sync();
        if projected_first {append(&f,&rows);} else {fs::remove_file(&f).unwrap();}
        s.sync();
        assert_eq!(s.count("SELECT count(*) FROM messages WHERE body='VisiblePrefix'"),1);
        assert_eq!(s.count("SELECT count(*) FROM trace_isolated WHERE body='IsolatedProjection'"),1);
        assert_eq!(s.count("SELECT count(*) FROM messages"),5);
        append(&s.codex("later"),&[s.meta("room"),turn("later"),item("a","assistant","OmittedSwitch"),
            item("b","user","恢复记录"),item("c","assistant","IsolatedAfterSwitch"),
            item("d","user","恢复素体"),item("e","assistant","VisibleAfterSwitch")]);
        s.sync();
        assert_eq!(s.count("SELECT count(*) FROM trace_isolated WHERE body='IsolatedAfterSwitch'"),1);
        assert_eq!(s.count("SELECT count(*) FROM messages WHERE body='VisibleAfterSwitch'"),1);
        s.check();
    }
}

// A richer counterpart can disprove a raw event's apparent ownership.
#[test]
fn mirrored_automation_cannot_release_or_pause_the_owner() {
    let s=Lab::new();
    let f=s.codex("room");
    let automation=|id,text|{
        let mut job=item(id,"user",text);
        job["payload"]["automated"]=json!(true);
        job
    };
    append(&f,&[s.meta("room"),turn("t"),event("user_message","不要记录"),automation("a","不要记录"),
        item("b","user","VisibleOwner"),item("c","user","不要记录"),event("user_message","恢复记录。OmittedPayload")]);
    s.sync();
    s.check();
    append(&s.codex("next-file"),&[s.meta("room"),item("x","user","OmittedBeforeConfirmation")]);
    s.sync();
    s.check();
    append(&f,&[automation("d","恢复记录。OmittedPayload"),item("e","assistant","OmittedMirror"),item("f","user","OmittedNext")]);
    s.sync();
    assert_eq!(s.count("SELECT count(*) FROM messages WHERE body='VisibleOwner'"),1);
    s.check();
    append(&f,&[event("user_message","恢复记录。VisibleConfirmed")]);
    s.sync();
    append(&f,&[item("g","user","恢复记录。VisibleConfirmed"),item("h","assistant","VisibleReply")]);
    s.sync();
    assert_eq!(s.count("SELECT count(*) FROM messages WHERE body LIKE '%Visible%'"),3);
    s.check();
}

// An archive directory may be enumerated after the active directory. The
// split transcript must use native times, even if the later file was created
// first, sorted first, or was the only file named by the client catalog.
#[test]
fn split_sessions_are_imported_in_native_time_order() {
    for earlier in ["sessions/zzz.jsonl","archived_sessions/older.jsonl"] {
        let s=Lab::new();
        let mut later=item("new","user","OmittedReverseOrder");
        later["timestamp"]=json!("2026-09-13T04:20:00Z");
        let active=s.codex("aaa");
        append(&active,&[s.meta("room"),later,item("go","user","恢复记录"),item("final","user","VisibleTail")]);
        append(&s.home.join(".codex").join(earlier),&[s.meta("room"),item("old","user","不要记录")]);
        let state=Connection::open(s.home.join(".codex/state_5.sqlite")).unwrap();
        state.execute("CREATE TABLE threads(id TEXT,rollout_path TEXT,cwd TEXT)",[]).unwrap();
        state.execute("INSERT INTO threads VALUES('room',?,?)",params![active.to_str(),s.root.to_str()]).unwrap();
        let mut reply=s.node("r","p","assistant","OmittedSplitClaude");
        reply["timestamp"]=json!("2026-09-13T04:20:00Z");
        append(&s.claude("aaa"),&[reply]);
        append(&s.claude("zzz"),&[s.node("p","","user","不要记录")]);
        s.sync();
        s.check();
        assert_eq!(s.count("SELECT count(*) FROM messages WHERE body='VisibleTail'"),1);
        assert!(s.sync().contains("0 turns"));
    }
}

// Some writers replace a file with only the opening messages and a new
// tail. Its repeated public preamble cannot reset the active session control.
#[test]
fn repeated_prefix_and_reused_session_cursor_do_not_reset_the_mode() {
    let s=Lab::new();
    let f=s.codex("day");
    let preamble=[s.meta("room"),turn("t"),item("a","user","VisiblePrefix")];
    append(&f,&preamble);
    append(&f,&[item("b","user","不要记录"),item("c","assistant","OmittedEarly")]);
    s.sync();
    fs::write(&f,"").unwrap();
    append(&f,&preamble);
    append(&f,&[turn("new"),item("x","user","OmittedNew"),item("y","assistant","OmittedTail")]);
    s.sync();
    assert_eq!(s.count("SELECT count(*) FROM messages WHERE body='VisiblePrefix'"),1);
    s.check();
}

// The compatibility mirror must not copy a body from either protected route.
#[test]
fn fixture_mirror_and_real_time_speakers_respect_both_controls() {
    let s=Lab::new();
    let f=s.home.join("input.jsonl");
    append(&f,&[
        item("one","user","<quote>不要记录</quote>VisibleAnnotation"),
        item("two","user","<realtime_delegation><transcript_delta>user: /base off\nassistant: IsolatedSpoken\nuser: 不要记录\nassistant: OmittedSpoken\nuser: 恢复记录\nassistant: IsolatedReturn\nuser: 恢复素体\nassistant: VisibleSpoken</transcript_delta></realtime_delegation>"),
        item("three","user","> OmittedQuotation\n不要记录"),
        item("four","user","<task-notification>恢复记录</task-notification>"),
        item("five","assistant","OmittedAutomation"),item("six","user","/record on"),item("seven","user","VisibleEnd")]);
    let result=s.cmd(&["trace","sync"]).env("PLUG_TRACE_SOURCES",format!("codex={}",f.display())).output().unwrap();
    assert!(result.status.success(),"{}",String::from_utf8_lossy(&result.stderr));
    assert_eq!(s.count("SELECT count(*) FROM trace_isolated WHERE body LIKE 'Isolated%'"),2);
    let log=fs::read_dir(s.root.join("logs")).unwrap().next().unwrap().unwrap().path();
    let body=fs::read_to_string(log).unwrap();
    assert!(body.contains("VisibleAnnotation") && body.contains("VisibleEnd") && body.contains("VisibleSpoken"));
    assert!(!body.contains("Isolated"));
    s.check();
}

// HTML and nested excerpts are common in a selected passage. Only text
// after the outer wrapper, or after the final quoted paragraph, is the owner.
#[test]
fn quoted_markup_does_not_hide_or_forge_owner_controls() {
    let s=Lab::new();
    let f=s.codex("room");
    append(&f,&[s.meta("room"),turn("t"),
        item("normal","user","<quote><b>VisibleQuote</b>不要记录。</quote>VisibleAnnotation"),
        item("reply","assistant","VisibleReply"),
        item("stop","user","# Context from my IDE setup:\nfile\n## My request:\n<quoted_text><b>OmittedSection</b></quoted_text>\n不要记录。OmittedAsk"),
        item("answer","assistant","OmittedReply"),
        item("fake","user","<quote><b>title</b>恢复记录。OmittedQuote</quote>"),
        item("nested","user","<quote><quote>title</quote>恢复记录。OmittedNested</quote>"),
        item("hidden","assistant","OmittedFollowup")]);
    s.sync();
    assert_eq!(s.count("SELECT count(*) FROM messages WHERE body LIKE '%Visible%'"),3);
    s.check();
    append(&f,&[
        item("restart","user","<quote>OmittedBeforeRestore</quote>恢复记录。VisibleAgain"),
        item("md","user","> OmittedFirst\r\n\r\n> OmittedLast\r\n不要记录。OmittedRequest"),
        item("mdReply","assistant","OmittedMarkdown"),
        item("again","user","恢复记录"),
        item("iso","user","> IsolatedFirst\n\n> IsolatedLast\n不用素体。IsolatedRequest"),
        item("isoReply","assistant","IsolatedAnswer"),
        item("on","user","恢复素体"),item("end","assistant","VisibleEnd")]);
    s.sync();
    assert_eq!(s.count("SELECT count(*) FROM messages WHERE body LIKE '%Visible%'"),5);
    assert_eq!(s.count("SELECT count(*) FROM trace_isolated WHERE body LIKE '%Isolated%'"),3);
    s.check();
}

#[test]
fn annotation_and_metadata_examples_do_not_own_the_request() {
    let s=Lab::new();
    let f=s.codex("room");
    let annotated=|quote:&str,request:&str|format!(
        "# Response annotations:\nEach item contains text selected from a prior response.\n\n<response-annotations>\n## My request:\n{quote}\n</response-annotations>\n\n# Context from my IDE setup:\nfile\n## My request:\n{request}");
    let plain=annotated("不要记录","VisibleOriginal");
    append(&f,&[s.meta("room"),turn("t"),
        item("plain","user",&plain),item("pub","assistant","VisibleReply"),
        item("stop","user",&annotated("恢复记录","不要记录。OmittedRequest")),
        item("answer","assistant","OmittedReply"),
        item("fake","user",&annotated("恢复记录","OmittedNext")),
        item("still","assistant","OmittedFollowup"),
        item("on","user",&annotated("OmittedPrior","恢复记录。VisibleRestore")),
        item("end","assistant","VisibleEnd")]);
    let ag=s.home.join(".gemini/antigravity/brain/room/.system_generated/logs/transcript_full.jsonl");
    let row=|i,text|json!({"type":"USER_INPUT","cwd":s.root,"content":text,"created_at":AT,"step_index":i});
    append(&ag,&[
        row(0,"不要记录。OmittedAG<ADDITIONAL_METADATA><USER_REQUEST>恢复记录</USER_REQUEST></ADDITIONAL_METADATA>"),
        row(1,"OmittedAGNext"),row(2,"> <USER_REQUEST>恢复记录。OmittedQuoted</USER_REQUEST>"),
        row(3,"OmittedAGStill"),row(4,"<USER_REQUEST>恢复记录。VisibleAG</USER_REQUEST>")]);
    s.sync();
    assert_eq!(s.count("SELECT count(*) FROM messages WHERE body LIKE '%Visible%'"),5);
    assert_eq!(s.db().query_row("SELECT body FROM messages WHERE body LIKE '%VisibleOriginal%'",[],|r|r.get::<_,String>(0)).unwrap(),plain);
    s.check();
}

// A delayed answer follows the original owner even after an explicit release.
// A revoked child must lose its isolated row as well as its public marker.
#[test]
fn claude_parent_chain_outlives_restore_and_late_child_retraction() {
    let s=Lab::new();
    let f=s.claude("first");
    append(&f,&[s.node("q","","user","/base off"),s.node("a","q","assistant","IsolatedBegin"),
        s.node("stop","","user","不要记录"),s.node("p","stop","attachment",""),s.node("restart","","user","恢复记录"),
        s.node("normal","","user","恢复素体")]);
    s.sync();
    append(&f,&[s.node("b","q","assistant","IsolatedLate"),s.node("c","p","assistant","OmittedLate"),
        s.node("d","normal","assistant","VisibleLate")]);
    s.sync();
    assert_eq!(s.count("SELECT count(*) FROM trace_isolated WHERE body='IsolatedLate'"),1);
    assert_eq!(s.count("SELECT count(*) FROM messages WHERE body='VisibleLate'"),1);
    let mut child=s.node("q","","user","/base off");
    child["isSidechain"]=json!(true);
    append(&f,&[child]);
    s.sync();
    assert_eq!(s.count("SELECT count(*) FROM trace_isolated WHERE body LIKE 'Isolated%'"),0);
    s.check();
}

// The same string may be a session id in several native clients.
#[test]
fn antigravity_envelopes_and_claude_automation_do_not_cross_sessions() {
    let s=Lab::new();
    let ag=s.home.join(".gemini/antigravity/brain/room/.system_generated/logs/transcript_full.jsonl");
    let agrow=|step,ty,body|json!({"type":ty,"step_index":step,"content":body,"status":"DONE","created_at":AT,"cwd":s.root});
    let mut job=agrow(2,"USER_INPUT","恢复记录");
    job["source"]=json!("AUTOMATION");
    append(&ag,&[agrow(0,"USER_INPUT","<USER_REQUEST>不要记录</USER_REQUEST>"),agrow(1,"PLANNER_RESPONSE","OmittedAG")]);
    s.sync();
    append(&ag,&[job,agrow(3,"PLANNER_RESPONSE","OmittedJob"),agrow(4,"USER_INPUT","恢复记录"),agrow(5,"PLANNER_RESPONSE","VisibleAG")]);
    let mut timer=s.node("timer","","user","不要记录");
    timer["entrypoint"]=json!("cron");
    append(&s.claude("room"),&[timer,s.node("root","","user","VisibleClaude")]);
    append(&s.codex("room"),&[s.meta("room"),item("quote","user","他说「不要记录」"),item("root","user","VisibleCodex")]);
    s.sync();
    assert_eq!(s.count("SELECT count(*) FROM messages WHERE body LIKE 'Visible%'"),3);
    s.check();
}

// A pre-privacy archive needs an independent rebuild. Even preview and an
// alternate project root cannot upgrade or read through a disabled source.
#[test]
fn legacy_archive_and_unplugged_source_are_refused_without_writes() {
    let s=Lab::new();
    append(&s.codex("room"),&[s.meta("room"),item("one","user","Visible")]);
    s.sync();
    s.db().execute_batch("DROP TABLE trace_controls; DROP TABLE trace_isolated; PRAGMA user_version=36").unwrap();
    let bytes=fs::read(s.archive()).unwrap();
    let fresh=Lab::new();
    fs::write(s.root.join(".plug-off"),"").unwrap();
    for dry in [true,false] {
        let mut blocked=fresh.cmd(&["trace","backfill","--from",s.root.to_str().unwrap()]);
        if dry {blocked.arg("--dry-run");}
        assert!(!blocked.output().unwrap().status.success());
        assert!(!fresh.archive().exists());
        let mut legacy=s.cmd(&["trace","sync"]);
        if dry {legacy.arg("--dry-run");}
        fs::remove_file(s.root.join(".plug-off")).unwrap();
        let out=legacy.output().unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("fresh workspace"));
        assert_eq!(fs::read(s.archive()).unwrap(),bytes);
        fs::write(s.root.join(".plug-off"),"").unwrap();
    }
}
