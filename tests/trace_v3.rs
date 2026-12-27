//! Native V3 adapters must work without an installed pilot or the legacy log folder.
//! Each test uses new client homes and a disposable project, even on a developer's PC.
mod support;

use rusqlite::{params,Connection};
use serde_json::{json,Value};
use std::{fs,io::Write,path::{Path,PathBuf},process::{Command,Output}};

struct Lab { home:PathBuf, root:PathBuf }
impl Lab {
    fn new(name:&str)->Self{
        let home=support::temp_dir().join(format!("trace-v3-{name}-{}-{}",std::process::id(),chrono::Utc::now().timestamp_nanos_opt().unwrap()));
        let root=home.join("project");fs::create_dir_all(&root).unwrap();
        fs::write(root.join("plug.yaml"),"shape_version: 2\nlanguage: English\n").unwrap();
        Self{home,root}
    }
    fn cmd(&self)->Command{
        let mut c=Command::new(env!("CARGO_BIN_EXE_plug"));
        c.arg("--root").arg(&self.root).args(["trace","sync"])
            .env("HOME",&self.home).env("USERPROFILE",&self.home)
            .env("CODEX_HOME",self.home.join(".codex")).env("CLAUDE_CONFIG_DIR",self.home.join(".claude"))
            .env_remove("PLUG_ROOT").env_remove("PLUG_TRACE_SOURCES");
        c
    }
    fn run(&self)->Output{
        let out=self.cmd().output().unwrap();
        assert!(out.status.success(),"{}",String::from_utf8_lossy(&out.stderr));out
    }
    fn db(&self)->Connection{Connection::open(self.root.join(".kb/archive-v3.sqlite")).unwrap()}
    fn health(&self)->Value{serde_json::from_slice(&fs::read(self.root.join(".kb/trace-health.json")).unwrap()).unwrap()}
    fn codex(&self,name:&str)->PathBuf{self.home.join(".codex/sessions").join(format!("{name}.jsonl"))}
    fn meta(&self)->Value{json!({"type":"session_meta","payload":{"id":"alpha","cwd":self.root}})}
}
impl Drop for Lab{
    fn drop(&mut self){let _=fs::remove_dir_all(&self.home);}
}
const TS:&str="2026-08-15T06:12:57.654Z";
fn input(id:&str,text:&str)->Value{
    json!({"type":"response_item","timestamp":TS,"payload":{"type":"message","role":"user","id":id,
        "content":[{"type":"input_text","text":text},{"type":"image","text":"PRIVATE_IMAGE"}]}})
}
fn write(path:&Path,rows:&[Value]){
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut f=fs::File::create(path).unwrap();for v in rows{writeln!(f,"{v}").unwrap();}
}
fn bodies(db:&Connection)->Vec<String>{
    db.prepare("SELECT body FROM messages ORDER BY ordinal").unwrap()
        .query_map([],|r|r.get(0)).unwrap().collect::<Result<_,_>>().unwrap()
}

#[test]
fn codex_turn_boundaries_quotes_and_realtime_speakers(){
    let lab=Lab::new("speakers");
    let answer=json!([{"question":"Choose the quoted option","answer":"my own answer"}]);
    write(&lab.codex("one"),&[
        lab.meta(),json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"first"}}),
        input("u","hello"),json!({"type":"event_msg","timestamp":TS,"payload":{"type":"user_message","message":"hello"}}),
        json!({"type":"response_item","timestamp":TS,"payload":{"type":"reasoning","role":"assistant","text":"hidden"}}),
        json!({"type":"response_item","timestamp":TS,"payload":{"type":"function_call_output","role":"user","text":"private"}}),
        json!({"type":"response_item","timestamp":TS,"payload":{"type":"message","id":"a","role":"assistant","phase":"final_answer",
            "content":[{"type":"output_text","text":"final sentence"}]}}),
        json!({"type":"event_msg","payload":{"type":"turn_aborted"}}),
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"second"}}),
        input("rt","<realtime_delegation><input>synthetic</input><transcript_delta>user: left\nassistant: right\nuser: again</transcript_delta></realtime_delegation>"),
        input("qa",&format!("<send_user_message_question_reply>{answer}</send_user_message_question_reply>")),
        input("bot","Automation: scheduled action"),
        input("relay","<subagent_notification>automated relay</subagent_notification>"),
    ]);
    lab.run();let db=lab.db();
    let actual:Vec<(String,String,String)>=db.prepare("SELECT role,kind,status FROM messages ORDER BY ordinal").unwrap()
        .query_map([],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap().collect::<Result<_,_>>().unwrap();
    assert_eq!(actual.iter().map(|p|p.0.as_str()).collect::<Vec<_>>(),
        ["user","assistant","user","assistant","user","quote","user","automation","automation"]);
    assert_eq!((&actual[1].1[..],&actual[1].2[..]),("final","interrupted"));
    assert_eq!(actual[6].1,"annotation");
    assert_eq!(&bodies(&db)[..7],["hello","final sentence","left","right","again","Choose the quoted option","my own answer"]);
    let pairs:i64=db.query_row("SELECT count(*) FROM messages a JOIN messages q ON a.parent_id=q.id
        WHERE (a.kind='annotation' AND q.role='quote') OR (a.kind='final' AND q.role='user')",[],|r|r.get(0)).unwrap();
    assert_eq!(pairs,2);
}

#[test]
fn cursor_survives_broken_tail_duplicate_sync_rotation_and_parallel_writers(){
    let lab=Lab::new("rotation");
    let path=lab.codex("one");
    let text="z".repeat(19000)+" unique ending";
    write(&path,&[lab.meta(),input("a",&text)]);
    let line=input("b","repeated").to_string();
    fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(&line.as_bytes()[..14]).unwrap();
    assert!(lab.cmd().arg("--dry-run").status().unwrap().success());
    assert!(!lab.root.join(".kb").exists());
    lab.run();
    assert_eq!(lab.health()["pilots"][1]["partial_lines"],1);
    assert_eq!(bodies(&lab.db()),[text]);
    let mut f=fs::OpenOptions::new().append(true).open(&path).unwrap();
    writeln!(f,"{}\n{}",&line[14..],input("c","repeated")).unwrap();drop(f);
    let mut workers:Vec<_>=(0..3).map(|_|lab.cmd().stdout(std::process::Stdio::null()).spawn().unwrap()).collect();
    for child in &mut workers{assert!(child.wait().unwrap().success())}
    assert_eq!(bodies(&lab.db()).len(),3);
    assert!(String::from_utf8_lossy(&lab.run().stdout).contains("0 turns"));
    write(&path,&[lab.meta(),input("d","rotated")]);lab.run();
    assert_eq!(bodies(&lab.db()).len(),4);
    assert_eq!(lab.health()["pilots"][1]["partial_lines"],0);
}

#[test]
fn only_exact_workspaces_and_explicit_text_reach_the_archive(){
    let lab=Lab::new("native");
    let slug=lab.root.to_string_lossy().replace(['\\','/',':'],"-");
    let cl=lab.home.join(".claude/projects").join(&slug).join("alpha.jsonl");
    write(&cl,&[
        json!({"type":"user","uuid":"1","timestamp":TS,"cwd":lab.root,"message":{"content":[
            {"type":"text","text":"credential api_key=NO_PLAINTEXT and safe"},{"type":"tool_result","text":"hidden"}]}}),
        json!({"type":"assistant","uuid":"2","timestamp":TS,"message":{"stop_reason":"end_turn","content":[
            {"type":"thinking","text":"SECRET_THINK"},{"type":"text","text":"safe ending"}]}}),
        json!({"type":"user","timestamp":TS,"isSidechain":true,"message":{"content":"child"}}),
        json!({"type":"user","timestamp":TS,"isMeta":true,"message":{"content":"meta"}}),
    ]);
    let ag=lab.home.join(".gemini/antigravity");
    fs::create_dir_all(&ag).unwrap();
    let db=Connection::open(ag.join("conversation_summaries.db")).unwrap();
    db.execute_batch("CREATE TABLE conversation_summaries(conversation_id TEXT,workspace_uris TEXT,nesting_depth INT)").unwrap();
    let uri=lab.root.to_string_lossy().replace('\\',"/").replace(':',"%3A");
    let uri=if uri.starts_with('/'){format!("file://{uri}")}else{format!("file:///{uri}")};
    db.execute("INSERT INTO conversation_summaries VALUES('session',?,0)",[json!([uri]).to_string()]).unwrap();
    let dir=ag.join("brain/session/.system_generated/logs");
    write(&dir.join("transcript.jsonl"),&[json!({"type":"USER_INPUT","created_at":TS,"content":"clipped"})]);
    write(&dir.join("transcript_full.jsonl"),&[
        json!({"type":"USER_INPUT","created_at":TS,"content":"<USER_REQUEST>full</USER_REQUEST><ADDITIONAL_METADATA>HIDDEN</ADDITIONAL_METADATA>"}),
        json!({"type":"PLANNER_RESPONSE","created_at":TS,"content":"reply","status":"DONE","thinking":"hidden"}),
    ]);
    write(&lab.codex("other"),&[json!({"type":"session_meta","payload":{"cwd":lab.home.join("other/project")}}),input("1","foreign")]);
    write(&lab.codex("sub"),&[json!({"type":"session_meta","payload":{"cwd":lab.root,"source":{"subagent":{}}}}),input("2","spawned")]);
    lab.run();let db=lab.db();let b=bodies(&db);
    assert_eq!(b.len(),4);assert!(b.iter().any(|s|s=="full"));
    assert!(b.iter().any(|s|s.contains("〔已遮：密钥〕")));
    assert!(!b.join(" ").contains("NO_PLAINTEXT"));
    assert_eq!(lab.health()["pilots"][1]["verified"],false);
    assert_eq!(lab.health()["pilots"][2]["verified"],true);
}

#[test]
fn database_only_threads_are_read_only_and_attributed(){
    let lab=Lab::new("db");
    let home=lab.home.join(".codex");fs::create_dir_all(&home).unwrap();
    let state=Connection::open(home.join("state_5.sqlite")).unwrap();
    state.execute_batch("CREATE TABLE threads(id TEXT,rollout_path TEXT,cwd TEXT,source TEXT,thread_source TEXT)").unwrap();
    state.execute("INSERT INTO threads VALUES('lost','missing.jsonl',?,'vscode','user')",[lab.root.to_str()]).unwrap();
    let path=home.join("thread_history_1.sqlite");
    let db=Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE thread_items(thread_id TEXT,item_json TEXT,turn_id TEXT,rollout_ordinal INTEGER,created_at_ms INTEGER,item_id TEXT,item_type TEXT);
        CREATE TABLE thread_turns(thread_id TEXT,turn_id TEXT,status TEXT);
        INSERT INTO thread_turns VALUES('lost','t','completed')").unwrap();
    for (i,item) in [json!({"type":"userMessage","content":[{"type":"text","text":"question"}]}),
                      json!({"type":"agentMessage","text":"answer","phase":"final_answer"}),
                      json!({"type":"reasoning","text":"hidden"})].iter().enumerate(){
        db.execute("INSERT INTO thread_items VALUES('lost',?,'t',?,1770000000000,?,?)",
            params![item.to_string(),i,i.to_string(),item["type"].as_str()]).unwrap();
    }
    drop(db);drop(state);
    let before=fs::read(&path).unwrap();lab.run();lab.run();
    assert_eq!(fs::read(path).unwrap(),before);
    assert_eq!(bodies(&lab.db()),["question","answer"]);
    assert_eq!(lab.health()["pilots"][1]["database_sessions"],1);
}

#[test]
fn relay_and_scheduled_answers_do_not_become_owner_finals(){
    let lab=Lab::new("timers");
    let slug=lab.root.to_string_lossy().replace(['\\','/',':'],"-");
    let cl=lab.home.join(".claude/projects").join(slug).join("alpha.jsonl");
    let mut rows=Vec::new();
    for (i,text) in ["Another Claude session sent a message:\n<agent-message>hello</agent-message>",
                   "[scheduled job · 08:00] automatic", "[定时检查 · 08:00] polling", "[check · 一次性 · 12:00] poll",
                   "[night 巡检] status", "the owner asks about timers"].iter().enumerate(){
        rows.push(json!({"type":"user","uuid":format!("q{i}"),"timestamp":TS,"cwd":lab.root,"message":{"content":text}}));
        rows.push(json!({"type":"assistant","uuid":format!("a{i}"),"timestamp":TS,
            "message":{"stop_reason":"end_turn","content":"response"}}));
    }
    write(&cl,&rows);lab.run();let db=lab.db();
    assert_eq!(db.query_row("SELECT count(*) FROM messages WHERE role='user'",[],|r|r.get::<_,i64>(0)).unwrap(),1);
    assert_eq!(db.query_row("SELECT count(*) FROM messages WHERE role='assistant' AND kind='final'",[],|r|r.get::<_,i64>(0)).unwrap(),1);
    assert_eq!(db.query_row("SELECT count(*) FROM messages WHERE role='assistant' AND kind='automation'",[],|r|r.get::<_,i64>(0)).unwrap(),5);
}

#[test]
fn metadata_secret_and_credential_inputs_never_reach_persistent_content(){
    let lab=Lab::new("mask");
    let secret="FAKE-SENSITIVE-123456";
    let mut rows=vec![lab.meta()];
    for (i,text) in [format!("Authorization: Bearer {secret}"),format!("Cookie: sid={secret}; more=data"),
        format!("{{\"password\":\"{secret} with spaces\"}}"),format!("api_key={secret}"),format!("https://u:{secret}@example.invalid"),
        format!("Bearer {secret}"), format!("# Files mentioned by the user:\n{secret}\n\n## My request:\nretain this"),
        format!("-----BEGIN PRIVATE KEY-----\n{secret}\n-----END PRIVATE KEY-----")].iter().enumerate(){
        rows.push(input(&i.to_string(),text));
    }
    write(&lab.codex("one"),&rows);lab.run();
    assert!(bodies(&lab.db()).contains(&"retain this".to_string()));
    let data=fs::read(lab.root.join(".kb/archive-v3.sqlite")).unwrap();
    assert!(!data.windows(secret.len()).any(|b|b==secret.as_bytes()));
}
