//! Scope changes must work across independent processes and an old archive.
//! Only disposable client homes, synthetic transcripts and local SQLite copies.
mod support;

use rusqlite::{params,Connection};
use serde_json::{json,Value};
use std::{fs,io::Write,path::{Path,PathBuf},process::{Command,Output}};

const AT:&str="2026-08-16T06:12:57.654Z";
struct Project { home:PathBuf,root:PathBuf,file:PathBuf }
impl Project {
    fn new(mapped:bool)->Self {
        let home=support::temp_dir().join(format!("scope-{}-{}",std::process::id(),chrono::Utc::now().timestamp_nanos_opt().unwrap()));
        let root=home.join("project");
        let file=home.join(".codex/sessions/native.jsonl");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(root.join("plug.yaml"),"shape_version: 2\nlanguage: English\n").unwrap();
        if mapped {
            let state=Connection::open(home.join(".codex/state_5.sqlite")).unwrap();
            state.execute_batch("CREATE TABLE threads(id TEXT,rollout_path TEXT,cwd TEXT,source TEXT)").unwrap();
            state.execute("INSERT INTO threads VALUES('thread',?,?,'vscode')",params![file.to_str(),root.to_str()]).unwrap();
        }
        Self{home,root,file}
    }
    fn command(&self,args:&[&str])->Command {
        let mut cmd=Command::new(env!("CARGO_BIN_EXE_plug"));
        cmd.arg("--root").arg(&self.root).args(args)
            .env("HOME",&self.home).env("USERPROFILE",&self.home)
            .env("CODEX_HOME",self.home.join(".codex")).env("CLAUDE_CONFIG_DIR",self.home.join(".claude"))
            .env_remove("PLUG_ROOT").env_remove("PLUG_TRACE_SOURCES").env_remove("ENTRYPLUG_BLIND_TICKET");
        cmd
    }
    fn success(out:Output)->String {
        assert!(out.status.success(),"{}",String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }
    fn run(&self,args:&[&str])->String {Self::success(self.command(args).output().unwrap())}
    fn sync(&self)->String {self.run(&["trace","sync","--pilot","codex"])}
    fn archive(&self)->PathBuf {self.root.join(".kb/archive-v3.sqlite")}
    fn db(&self)->Connection {Connection::open(self.archive()).unwrap()}
    fn count(&self,q:&str)->i64 {self.db().query_row(q,[],|r|r.get(0)).unwrap()}
    fn meta(&self)->Value {json!({"type":"session_meta","payload":{"id":"thread","cwd":self.root}})}
    fn append(&self,items:&[Value]) {
        let mut stream=fs::OpenOptions::new().create(true).append(true).open(&self.file).unwrap();
        for v in items {writeln!(stream,"{v}").unwrap();}
    }
    fn mixed(&self)->Vec<Value>{
        vec![self.meta(),context("one",&self.root),item("q1","user","Bluebell request"),item("a1","assistant","Bluebell reply"),
             context("foreign",&self.root.join("sub")),item("q2","user","Marigold request"),item("a2","assistant","Marigold reply"),
             context("three",&self.root),item("q3","user","Juniper request"),item("a3","assistant","Juniper reply")]
    }
    fn projected(&self,turn_directory:bool)->Connection {
        let db=Connection::open(self.home.join(".codex/thread_history_1.sqlite")).unwrap();
        db.execute_batch("CREATE TABLE thread_turns(thread_id TEXT,turn_id TEXT,status TEXT);
            CREATE TABLE thread_items(thread_id TEXT,item_json TEXT,turn_id TEXT,rollout_ordinal INTEGER,
                created_at_ms INTEGER,item_id TEXT,item_type TEXT);
            CREATE TABLE thread_history_projection_state(thread_id TEXT,next_rollout_ordinal INTEGER,
                next_rollout_byte_offset INTEGER,items_revision INTEGER,items_revision_byte_offset INTEGER);
            INSERT INTO thread_history_projection_state VALUES('thread',6,200,1,200)").unwrap();
        if turn_directory {db.execute("ALTER TABLE thread_turns ADD COLUMN cwd TEXT",[]).unwrap();}
        for (i,(turn,word)) in [("one","Bluebell"),("foreign","Marigold"),("three","Juniper")].into_iter().enumerate() {
            db.execute("INSERT INTO thread_turns(thread_id,turn_id,status) VALUES('thread',?,'completed')",[turn]).unwrap();
            if turn_directory {
                let path=if i==1 {self.root.join("sub")} else {self.root.clone()};
                db.execute("UPDATE thread_turns SET cwd=? WHERE turn_id=?",params![path.to_str(),turn]).unwrap();
            }
            for (j,(role,label)) in [("userMessage","request"),("agentMessage","reply")].into_iter().enumerate(){
                let item=json!({"type":role,"phase":"finalAnswer","text":format!("{word} {label}")});
                let n=i*2+j;
                db.execute("INSERT INTO thread_items VALUES('thread',?,?,?,1780000000000,?,?)",
                    params![item.to_string(),turn,n,format!("item-{n}"),role]).unwrap();
            }
        }
        db
    }
    fn invisible(&self) {
        for options in [&["--topic","Marigold"][..], &["--topic","Marigold","--blind"],&["--session","thread"]] {
            let mut args=vec!["catchup","--full","--json"];args.extend(options);
            assert!(!self.run(&args).contains("Marigold"));
        }
        let hidden=self.command(&["handoff","open","--topic","Marigold","--focus","review"]).output().unwrap();
        assert!(!hidden.status.success());
        for flag in ["--history","--no-stale"] {
            let view:Value=serde_json::from_str(&self.run(&["search","Marigold","--scope","logs","--json",flag])).unwrap();
            assert_eq!(view["total"],0);
        }
    }
}
impl Drop for Project {fn drop(&mut self){let _=fs::remove_dir_all(&self.home);}}
fn context(turn:&str,path:&Path)->Value {json!({"type":"turn_context","timestamp":AT,"payload":{"turn_id":turn,"cwd":path}})}
fn start(turn:&str)->Value {json!({"type":"event_msg","timestamp":AT,"payload":{"type":"task_started","turn_id":turn}})}
fn item(id:&str,role:&str,text:&str)->Value {
    json!({"type":"response_item","timestamp":AT,"payload":{"type":"message","role":role,"id":id,
        "phase":"final_answer","content":[{"type":"text","text":text}]}})
}

#[test]
fn session_mapping_never_overrides_a_turn_directory() {
    for mapped in [true,false] {
        let p=Project::new(mapped);
        p.append(&p.mixed());
        let before=fs::read(&p.file).unwrap();
        p.sync();
        assert_eq!(p.count("SELECT count(*) FROM messages WHERE role IN ('user','assistant')"),4);
        assert_eq!(p.count("SELECT count(*) FROM messages WHERE kind='scope_break' AND role='automation' AND body=''"),1);
        assert_eq!(p.count("SELECT count(*) FROM messages a JOIN messages q ON a.parent_id=q.id
            WHERE a.role='assistant' AND q.role='user' AND a.turn_id=q.turn_id"),2);
        assert_eq!(p.count("SELECT count(*) FROM messages WHERE body LIKE '%Marigold%'"),0);
        assert!(!fs::read(p.archive()).unwrap().windows(8).any(|w|w==b"Marigold"));
        p.run(&["index"]);
        p.invisible();
        assert!(p.run(&["catchup","--topic","Juniper"]).contains("Juniper reply"));
        assert!(p.sync().contains("0 turns"));
        assert_eq!(fs::read(&p.file).unwrap(),before);
    }
}

#[test]
fn every_directory_transition_survives_restart_and_discards_old_parent_and_mirrors() {
    let p=Project::new(true);
    let outside=p.root.join("other");
    p.append(&[p.meta(),start("a"),context("a",&p.root),
        json!({"type":"event_msg","timestamp":AT,"payload":{"type":"user_message","message":"repeat"}})]);
    p.sync();
    p.append(&[start("b"),context("b",&outside)]);
    p.sync();
    p.append(&[item("foreign","user","Marigold"),item("foreign-a","assistant","hidden"),
        json!({"type":"event_msg","timestamp":AT,"payload":{"type":"turn_aborted","turn_id":"a"}})]);
    p.sync();
    p.append(&[start("none"),json!({"type":"turn_context","payload":{"turn_id":"none"}}),
        item("without","user","unknown scope")]);
    p.sync();
    p.append(&[context("a",&p.root),item("orphan","assistant","unpaired"),item("new","user","repeat")]);
    p.sync();
    p.append(&[item("answer","assistant","back home")]);
    p.sync();
    assert_eq!(p.count("SELECT count(*) FROM messages WHERE role='user' AND body='repeat'"),2);
    assert_eq!(p.count("SELECT count(*) FROM messages WHERE body IN ('Marigold','hidden','unknown scope')"),0);
    assert_eq!(p.count("SELECT count(*) FROM trace_interruptions"),0);
    assert_eq!(p.count("SELECT count(*) FROM messages WHERE body='unpaired' AND kind='unattributed' AND parent_id=''"),1);
    assert_eq!(p.count("SELECT count(*) FROM messages r JOIN messages q ON r.parent_id=q.id
        WHERE r.body='back home' AND q.ordinal>(SELECT ordinal FROM messages WHERE kind='scope_break')"),1);
    assert!(p.sync().contains("0 turns"));
}

#[test]
fn initial_admission_and_malformed_or_missing_directories_fail_closed() {
    let p=Project::new(false);
    p.append(&[context("a",&p.root),item("no-session","user","missing session metadata")]);
    p.sync();
    assert_eq!(p.count("SELECT count(*) FROM messages"),0);
    fs::write(&p.file,"").unwrap();
    p.append(&[p.meta(),context("a",&p.root),item("q1","user","initial"),
        start("u"),item("u","user","unproven"),context("b",&p.root),item("q2","user","allowed")]);
    p.sync();
    writeln!(fs::OpenOptions::new().append(true).open(&p.file).unwrap(),"{{invalid").unwrap();
    p.sync();
    p.append(&[item("z","assistant","hidden"),context("c",&p.root),item("q3","user","restored")]);
    for cwd in [json!(""),json!(null),json!(42)] {
        p.append(&[json!({"type":"turn_context","payload":{"turn_id":"bad","cwd":cwd}}),
            item("invalid","user","invalid directory")]);
        p.sync();
    }
    assert_eq!(p.count("SELECT count(*) FROM messages WHERE role IN ('user','assistant')"),3);
    assert_eq!(p.count("SELECT count(*) FROM messages WHERE body IN ('initial','allowed','restored')"),3);
    assert!(p.count("SELECT json_extract(report,'$.gaps') FROM trace_checks WHERE pilot='codex'")>0);
}

#[test]
fn unscoped_archive_is_rechecked_without_losing_rows_or_leaking_through_old_index() {
    let p=Project::new(true);
    p.append(&p.mixed());
    // The explicit fixture adapter models the old session-only importer.
    Project::success(p.command(&["trace","sync"]).env("PLUG_TRACE_SOURCES",format!("codex={}",p.file.display())).output().unwrap());
    p.run(&["index"]);
    let foreign:String=p.db().query_row("SELECT id FROM messages WHERE body='Marigold request'",[],|r|r.get(0)).unwrap();
    let kept:String=p.db().query_row("SELECT id FROM messages WHERE body='Juniper request'",[],|r|r.get(0)).unwrap();
    assert!(p.run(&["search","Marigold","--scope","logs"]).contains("Marigold"));
    let before=fs::read(p.archive()).unwrap();
    let dry=p.command(&["trace","sync","--dry-run"]).output().unwrap();
    assert!(dry.status.success());
    assert!(String::from_utf8_lossy(&dry.stderr).contains("would isolate 2"));
    assert_eq!(before,fs::read(p.archive()).unwrap());
    p.sync();
    assert_eq!(p.count("SELECT count(*) FROM trace_quarantine WHERE body LIKE 'Marigold%'"),2);
    assert_eq!(p.count("SELECT count(*) FROM messages WHERE kind<>'scope_break'"),4);
    assert_eq!(p.count("SELECT json_extract(report,'$.quarantined') FROM trace_checks WHERE pilot='codex'"),2);
    assert!(!p.run(&["catchup","--id",&foreign,"--json"]).contains("Marigold"));
    assert!(p.run(&["catchup","--id",&kept,"--json"]).contains("Juniper reply"));
    p.invisible();
    p.run(&["index"]);
    p.invisible();
    p.append(&[context("after",&p.root),item("after","user","next local question")]);
    p.sync();
    assert!(p.run(&["catchup","--json"]).contains("next local question"));
    assert_eq!(p.count("SELECT count(*) FROM trace_quarantine"),2);
    assert!(p.sync().contains("0 turns"));
}

#[test]
fn projection_never_reinstates_excluded_turns_after_a_rollout_moves_or_disappears() {
    for projection_first in [true,false] {
        let p=Project::new(true);
        let db=p.projected(false);
        if projection_first {
            p.sync();
            assert_eq!(p.count("SELECT count(*) FROM messages WHERE role='user'"),3);
        }
        p.append(&p.mixed());
        let moved=p.file.with_file_name("moved.jsonl");
        fs::rename(&p.file,&moved).unwrap();
        p.sync();
        assert_eq!(p.count("SELECT count(*) FROM messages WHERE role='user'"),2);
        assert_eq!(p.count("SELECT count(*) FROM messages WHERE body LIKE 'Marigold%'"),0);
        fs::rename(&moved,moved.with_extension("retired")).unwrap();
        db.execute("UPDATE thread_history_projection_state SET items_revision=2",[]).unwrap();
        p.sync();
        assert_eq!(p.count("SELECT count(*) FROM messages WHERE body LIKE 'Marigold%'"),0);
        assert_eq!(p.count("SELECT count(*) FROM messages WHERE role='user'"),2);
        assert!(p.count("SELECT json_extract(report,'$.gaps') FROM trace_checks WHERE pilot='codex'")>0);
    }
}

#[test]
fn database_turn_directories_override_thread_scope_even_if_offsets_do_not_change() {
    let p=Project::new(true);
    let db=p.projected(true);
    p.sync();
    assert_eq!(p.count("SELECT count(*) FROM messages WHERE role='user'"),2);
    assert_eq!(p.count("SELECT count(*) FROM messages WHERE body LIKE 'Marigold%'"),0);
    db.execute("UPDATE thread_turns SET cwd=? WHERE turn_id='three'",[p.home.to_str()]).unwrap();
    p.sync();
    assert_eq!(p.count("SELECT count(*) FROM messages WHERE role='user'"),1);
    assert_eq!(p.count("SELECT count(*) FROM messages WHERE body LIKE 'Juniper%'"),0);
    assert_eq!(p.count("SELECT count(*) FROM trace_quarantine WHERE body LIKE 'Juniper%'"),2);
    assert!(p.sync().contains("0 turns"));
}

#[test]
fn old_unrecoverable_sources_are_preserved_outside_the_query_surface() {
    let p=Project::new(false);
    p.append(&[p.meta(),item("question","user","Unavailable history")]);
    p.sync();
    // Model the previous release, whose file cursor and health report had no scope flag.
    p.db().execute_batch("UPDATE trace_sources SET cursor=json_remove(cursor,'$.scoped');
        UPDATE trace_checks SET report=json_remove(report,'$.turn_scope')").unwrap();
    let retired=p.file.with_extension("retired");
    fs::rename(&p.file,&retired).unwrap();
    p.sync();
    assert_eq!(p.count("SELECT count(*) FROM messages"),0);
    assert_eq!(p.count("SELECT count(*) FROM trace_quarantine WHERE body='Unavailable history'"),1);
    fs::rename(&retired,&p.file).unwrap();
    p.sync();
    assert_eq!(p.count("SELECT count(*) FROM messages WHERE body='Unavailable history'"),1);
}

#[test]
fn late_or_corrected_context_retracts_only_the_unverified_rows() {
    let p=Project::new(false);
    p.append(&[p.meta(),start("late"),item("late","user","stale")]);
    p.sync();
    p.append(&[context("late",&p.home),context("ok",&p.root),item("ok","user","current")]);
    p.sync();
    assert_eq!(p.count("SELECT count(*) FROM messages WHERE body='stale'"),0);
    assert_eq!(p.count("SELECT count(*) FROM messages WHERE body='current'"),1);
    let p=Project::new(false);
    let mut rows=p.mixed();
    rows[4]=context("foreign",&p.root);
    p.append(&rows);
    p.sync();
    fs::write(&p.file,"").unwrap();
    p.append(&p.mixed());
    p.sync();
    assert_eq!(p.count("SELECT count(*) FROM messages WHERE body LIKE 'Marigold%'"),0);
    assert_eq!(p.count("SELECT count(*) FROM messages WHERE role='user'"),2);
}

#[test]
fn compacted_ordinal_prefix_survives_large_unicode_payloads_without_hiding_context() {
    let p=Project::new(false);
    p.append(&[p.meta(),context("a",&p.root),item("owner","user","before")]);
    let mut out=fs::OpenOptions::new().append(true).open(&p.file).unwrap();
    let head=format!(r#"{{"timestamp":"{AT}","ordinal":7,"type":"compacted","payload":{{"text":""#);
    write!(out,"{head}{}"," ".repeat(255-head.len())).unwrap();
    let block="é".repeat(32768);
    for _ in 0..513 {write!(out,"{block}").unwrap();}
    writeln!(out,"\"}}}}").unwrap();
    drop(out);
    p.append(&[item("reply","assistant","after"),json!({"type":"turn_context","payload":{
        "example":{"type":"compacted","payload":{}},"turn_id":"other","cwd":p.home}}),
        item("skip","user","excluded")]);
    p.sync();
    assert_eq!(p.count("SELECT json_extract(report,'$.gaps') FROM trace_checks WHERE pilot='codex'"),0);
    assert_eq!(p.count("SELECT count(*) FROM messages WHERE body='excluded'"),0);
    assert!(p.run(&["catchup","--json"]).contains("after"));
}

#[test]
fn context_free_voice_is_item_local_and_requires_exact_metadata_in_an_unmixed_session() {
    let delegation=|id:&str,turn:&str|json!({"type":"response_item","timestamp":AT,"payload":{
        "id":id,"type":"message","role":"user","internal_chat_message_metadata_passthrough":{
            "turn_id":turn,"content_item_kinds":["user.text"]},
        "content":[{"type":"input_text","text":format!("<realtime_delegation><input>bridge</input><transcript_delta>user: {id}</transcript_delta></realtime_delegation>")}]}});
    for mapped in [true,false] {
        let p=Project::new(mapped);
        p.append(&[p.meta(),context("a",&p.root),item("first","user","current"),start("voice")]);
        p.sync();
        let segment=|role| json!({"type":"realtime_item","timestamp":AT,"payload":{
            "type":"transcript_segment","role":role,"text":"raw segment must not create a turn"}});
        p.append(&[segment("user"),delegation("delegated","voice"),segment("assistant"),
            start("voice2"),delegation("second","voice2")]);
        p.sync();
        assert_eq!(p.count("SELECT count(*) FROM messages WHERE role='user'"),3);
        assert_eq!(p.count("SELECT json_extract(report,'$.gaps') FROM trace_checks WHERE pilot='codex'"),0);
        p.append(&[item("leak","user","must not inherit"),context("foreign",&p.home),start("b"),
            delegation("outside","b"),context("again",&p.root),start("c"),delegation("mixed","c")]);
        p.sync();
        assert_eq!(p.count("SELECT count(*) FROM messages WHERE role='user'"),3);
    }
    let p=Project::new(true);
    p.append(&[p.meta(),context("a",&p.root),start("voice"),delegation("mismatch","another")]);
    p.sync();
    assert_eq!(p.count("SELECT count(*) FROM messages WHERE role='user'"),0);
}

#[test]
fn late_voice_scope_rejects_only_the_contradicted_turn_and_invalidates_a_review() {
    for mapped in [true,false] {
        let p=Project::new(mapped);
        let voice=|turn:&str,text:&str|json!({"type":"response_item","timestamp":AT,"payload":{
            "type":"message","id":turn,"role":"user","internal_chat_message_metadata_passthrough":{
                "turn_id":turn,"content_item_kinds":["user.text"]},
            "content":[{"type":"input_text","text":format!("<realtime_delegation><input>bridge</input><transcript_delta>{text}</transcript_delta></realtime_delegation>")}]}});
        p.append(&[p.meta(),context("a",&p.root),item("local","user","Bluebell draft"),
            start("verified"),voice("verified","user: local only"),context("verified",&p.root),
            start("kept"),voice("kept","user: valid without context"),
            start("v"),voice("v","user: Bluebell approved\nassistant: peer\nuser: yes")]);
        p.sync();
        let brief:Value=serde_json::from_str(&p.run(&["handoff","open","--topic","Bluebell","--focus","review"])).unwrap();
        assert!(brief.to_string().contains("Bluebell approved"));
        if mapped {
            // An unscoped transport gap resets the active turn but cannot erase
            // the identity of a provisional delegation awaiting its directory.
            p.append(&[item("gap","assistant","scope missing")]);
            p.sync();
            assert_eq!(p.count("SELECT count(*) FROM messages WHERE body='scope missing'"),0);
        }
        p.append(&[context("v",&p.home),item("not-local","user","foreign"),
            context("c",&p.root),item("back","user","returned")]);
        let before=fs::read(p.archive()).unwrap();
        p.run(&["trace","sync","--pilot","codex","--dry-run"]);
        assert_eq!(before,fs::read(p.archive()).unwrap());
        p.sync();
        assert_eq!(p.count("SELECT count(*) FROM messages WHERE turn_id='v' AND kind<>'scope_break'"),0);
        assert_eq!(p.count("SELECT count(*) FROM trace_quarantine WHERE turn_id='v'"),3);
        assert_eq!(p.count("SELECT count(*) FROM messages WHERE body IN ('local only','valid without context','Bluebell draft','returned')"),4);
        assert!(!p.run(&["catchup","--topic","Bluebell","--blind"]).contains("approved"));
        let old=p.command(&["catchup","--json"]).env("ENTRYPLUG_BLIND_TICKET",brief["ticket"].as_str().unwrap()).output().unwrap();
        assert!(!old.status.success() && old.stdout.is_empty());
        assert!(p.sync().contains("0 turns"));
        // A cursor at EOF from an earlier build could leave the provisional
        // voice visible. Recheck the source even without additional bytes.
        p.db().execute_batch("INSERT INTO messages SELECT * FROM trace_quarantine;
            UPDATE trace_sources SET cursor=json_remove(cursor,'$.scope_markers')").unwrap();
        p.sync();
        assert_eq!(p.count("SELECT count(*) FROM messages WHERE turn_id='v' AND kind<>'scope_break'"),0);
        assert_eq!(p.count("SELECT count(*) FROM messages WHERE body='valid without context'"),1);
        assert!(p.sync().contains("0 turns"));
    }
}
