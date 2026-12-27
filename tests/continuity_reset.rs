//! Incremental archive and ticket regressions through a disposable native source.
use serde_json::{json,Value};
use std::{fs,io::Write,path::PathBuf,process::{Command,Stdio}};

struct Project(PathBuf);
impl Drop for Project {
    fn drop(&mut self) {let _=fs::remove_dir_all(&self.0);}
}
impl Project {
    fn new()->Self {
        let root=std::env::temp_dir().join(format!("resume-{}-{}",std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()));
        fs::create_dir_all(root.join(".codex/sessions")).unwrap();
        fs::write(root.join("plug.yaml"),"shape_version: 2\n").unwrap();
        Self(root)
    }
    fn command(&self,args:&[&str])->Command {
        let mut c=Command::new(env!("CARGO_BIN_EXE_plug"));
        c.current_dir(&self.0).arg("--root").arg(&self.0).args(args)
            .env("HOME",&self.0).env("USERPROFILE",&self.0)
            .env("CODEX_HOME",self.0.join(".codex")).env("CLAUDE_CONFIG_DIR",self.0.join(".claude"))
            .env_remove("PLUG_ROOT").env_remove("PLUG_TRACE_SOURCES").env_remove("ENTRYPLUG_BLIND_TICKET");
        c
    }
    fn run(&self,args:&[&str])->String {
        let out=self.command(args).output().unwrap();
        assert!(out.status.success(),"{args:?} {}",String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }
    fn open(&self)->Value {
        let raw=self.run(&["handoff","open","--topic","Juniper","--focus","scope"]);
        assert!(!raw.contains("peer-only"));
        serde_json::from_str(&raw).unwrap()
    }
    fn update(&self,replace:bool,session:&str,id:u32,time:&str,owner:&str) {
        let mut log=fs::OpenOptions::new().create(true).write(true).append(!replace).truncate(replace)
            .open(self.0.join(format!(".codex/sessions/{session}.jsonl"))).unwrap();
        if replace {
            writeln!(log,"{}",json!({"type":"session_meta","payload":{"id":session,"cwd":self.0}})).unwrap();
        }
        for (role,body) in [("user",owner),("assistant","peer-only")] {
            let row=json!({"type":"response_item","timestamp":time,"payload":{
                "id":format!("{role}{id}"),"type":"message","role":role,"phase":"final_answer",
                "content":[{"type":"text","text":body}]}});
            writeln!(log,"{row}").unwrap();
        }
    }
    fn compare(&self,ticket:&str)->std::process::Output {
        let mut child=self.command(&["handoff","compare",ticket])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(b"Recheck scope before proceeding").unwrap();
        child.wait_with_output().unwrap()
    }
    fn stale(&self,old:&Value) {
        let ticket=old["ticket"].as_str().unwrap();
        let read=self.command(&["catchup","--json"]).env("ENTRYPLUG_BLIND_TICKET",ticket).output().unwrap();
        assert!(!read.status.success() && read.stdout.is_empty());
        let result=self.compare(ticket);
        assert!(!result.status.success() && result.stdout.is_empty());
        assert!(String::from_utf8_lossy(&result.stderr).contains("evidence or project changed"));
    }
}

#[test]
fn rotated_same_session_restarts_ordinals_without_erasing_later_owner_input() {
    let p=Project::new();
    let initial="2026-12-26T23:58:11+11:00";
    let after="2026-12-27T00:01:11+11:00";
    p.update(true,"main",1,initial,"Juniper can ship.");
    p.update(false,"main",2,initial,"B");
    p.update(false,"main",3,initial,"批准");
    p.run(&["trace","sync"]);
    let old=p.open();
    assert_eq!(old["owner_turns"][0]["text"],"批准");
    p.update(true,"main",4,after,"Actually I have to check with a colleague first. Please wait for her reply.");
    p.run(&["trace","sync"]);
    p.stale(&old);
    let pending=p.open();
    let pointer=&pending["owner_turns"][0]["unverified_followup"];
    assert!(pointer["id"].is_string());
    for extra in [vec![],vec!["--blind"]] {
        let mut args=vec!["catchup","--topic","Juniper","--json"];
        args.extend(extra);
        let v:Value=serde_json::from_str(&p.run(&args)).unwrap();
        assert_eq!(v["turns"][0]["unverified_followup"],*pointer);
        assert!(!v.to_string().contains("colleague"));
    }
    p.update(true,"main",5,after,"第二次审批也先缓缓。");
    p.run(&["trace","sync"]);
    p.stale(&pending);
    p.update(false,"main",6,"2026-12-27T00:02:11+11:00","Juniper draft only.");
    p.run(&["trace","sync"]);
    let fresh=p.open();
    assert_eq!(fresh["owner_turns"][0]["text"],"Juniper draft only.");
    assert!(fresh["owner_turns"][0]["unverified_followup"].is_null());
}

#[test]
fn unknown_objects_cannot_inherit_a_prior_topic_from_a_leading_verb_or_article() {
    let p=Project::new();
    let cases=["Stop Azalea now.","Cancel Azalea's approval.","不要发 Azalea 啦。",
        "A completely different project is ready.","No approval for project Azalea."];
    for i in 0..cases.len() {
        p.update(true,&format!("s{i}"),1,"2026-12-26T08:00:00Z","Juniper ready?");
    }
    p.run(&["trace","sync"]);
    let old=p.open();
    for (i,body) in cases.iter().enumerate() {
        p.update(false,&format!("s{i}"),2,"2026-12-26T08:01:00Z",body);
    }
    p.run(&["trace","sync"]);
    p.stale(&old);
    let fresh=p.open();
    let turns=fresh["owner_turns"].as_array().unwrap();
    assert_eq!(turns.len(),cases.len());
    for row in turns {
        assert_eq!(row["text"],"Juniper ready?");
        assert!(row["unverified_followup"]["id"].is_string());
    }
}

#[test]
fn filled_window_limits_are_visible_to_sender_reviewer_and_comparison() {
    let p=Project::new();
    for i in 0..7 {
        p.update(true,&format!("s{i}"),1,"2026-12-26T08:00:00Z","Juniper ready?");
    }
    p.run(&["trace","sync"]);
    let brief=p.open();
    assert_eq!(brief["owner_turns"].as_array().unwrap().len(),6);
    let note=brief["scope_note"].as_str().unwrap();
    assert!(note.contains("sessions"));
    let ticket=brief["ticket"].as_str().unwrap();
    let read=p.command(&["catchup","--json"]).env("ENTRYPLUG_BLIND_TICKET",ticket).output().unwrap();
    assert!(read.status.success());
    let bound:Value=serde_json::from_slice(&read.stdout).unwrap();
    assert_eq!(bound["scope_note"],note);
    let result=p.compare(ticket);
    assert!(result.status.success());
    let comparison:Value=serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(comparison["peer_evidence"]["scope_note"],note);
}

#[test]
fn late_claude_parent_resolves_only_its_explicit_reply_outside_blind_mode() {
    let p=Project::new();
    let slug=p.0.to_string_lossy().replace(['\\','/',':'],"-");
    let dir=p.0.join(".claude/projects").join(slug);
    fs::create_dir_all(&dir).unwrap();
    let mut file=fs::File::create(dir.join("reverse.jsonl")).unwrap();
    let reply=json!({"type":"assistant","timestamp":"2026-12-26T08:03:00Z","uuid":"a",
        "parentUuid":"u","sessionId":"reverse","cwd":p.0,
        "message":{"stop_reason":"end_turn","content":"peer-only"}});
    let user=json!({"type":"user","timestamp":"2026-12-26T08:01:00Z","uuid":"u",
        "sessionId":"reverse","cwd":p.0,"message":{"content":"Juniper ready?"}});
    writeln!(file,"{reply}\n{user}").unwrap();
    p.run(&["trace","sync"]);
    let ordinary:Value=serde_json::from_str(&p.run(&["catchup","--topic","Juniper","--json"])).unwrap();
    let row=&ordinary["turns"][0];
    assert_eq!(row["reply"]["text"],"peer-only");
    assert_eq!(row["reply"]["parent_id"],row["message"]["id"]);
    assert!(!p.run(&["catchup","--topic","Juniper","--blind"]).contains("peer-only"));
    assert!(!p.run(&["catchup","--topic","Juniper","--before","2026-12-26T08:03:00Z"]).contains("peer-only"));
    assert_eq!(p.open()["owner_turns"][0]["text"],"Juniper ready?");
}
