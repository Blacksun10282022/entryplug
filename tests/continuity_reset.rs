//! Incremental archive and ticket regressions through a disposable native source.
mod support;

use serde_json::{json,Value};
use std::{fs,io::Write,path::PathBuf,process::{Command,Stdio}};

struct Project(PathBuf);
impl Drop for Project {
    fn drop(&mut self) {let _=fs::remove_dir_all(&self.0);}
}
impl Project {
    fn new()->Self {
        // Concurrent tests can receive the same Windows clock tick.
        let root=support::temp_dir().join(format!("resume-{}-{}-{:?}",std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap(),std::thread::current().id()));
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
fn separate_excerpts_require_intent_and_never_join_an_ordinary_handoff() {
    let p=Project::new();
    let at="2026-12-26T12:01:11+11:00";
    for (i,body) in ["不用素体，OrchidSample","不要记录。OrchidPaused","恢复记录，OrchidExtra","恢复素体，ordinarybird"].iter().enumerate(){
        p.update(i==0,"sample",i as u32,at,body);
    }
    p.run(&["trace","sync"]);
    p.run(&["index"]);
    let find=|args:&[&str]|serde_json::from_str::<Value>(&p.run(args)).unwrap();
    let hidden=find(&["catchup","--isolated","--topic","oRCHID","--blind","--json"]);
    assert_eq!(hidden["turns"].as_array().unwrap().len(),2);
    assert!(!hidden.to_string().contains("peer-only") && !hidden.to_string().contains("Paused"));
    let row=&hidden["turns"][0]["message"];
    let id=row["id"].as_str().unwrap();
    let session=row["session"].as_str().unwrap();
    assert_eq!(find(&["catchup","--isolated","--id",id,"--json"])["turns"][0]["message"],*row);
    assert_eq!(find(&["catchup","--isolated","--session",session,"--json"])["turns"].as_array().unwrap().len(),4);
    assert_eq!(find(&["catchup","--isolated","--session",session,"--before","2026-01-01","--json"])["turns"],json!([]));
    for args in [&["catchup","--isolated"][..],&["catchup","--isolated","--id",id,"--blind"],
        &["handoff","open","--topic","Orchid","--focus","test","--isolated","yes"]] {
        assert!(!p.command(args).output().unwrap().status.success());
    }
    let plain=p.run(&["catchup","--json"]);
    assert!(plain.contains("ordinarybird") && !plain.contains("Orchid"));
    assert!(!p.run(&["search","OrchidSample","--scope","logs","--history","--json"]).contains("不用素体"));
    for args in [&["catchup","--id",id,"--json"][..],&["handoff","open","--topic","Orchid","--focus","test"]] {
        let output=p.command(args).output().unwrap();
        assert!(!String::from_utf8_lossy(&output.stdout).contains("OrchidSample"));
    }
    let mut child=p.command(&["mcp"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut pipe=child.stdin.take().unwrap();
    for (i,a) in [json!({"id":id}),json!({"isolated":true}),json!({"isolated":true,"id":id})].iter().enumerate() {
        writeln!(pipe,"{}",json!({"jsonrpc":"2.0","id":i+1,"method":"tools/call","params":{"name":"catchup","arguments":a}})).unwrap();
    }
    drop(pipe);
    let reply=String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap();
    let results=reply.lines().map(|s|serde_json::from_str::<Value>(s).unwrap()["result"].clone()).collect::<Vec<_>>();
    assert_eq!(results.len(),3);
    assert!(!results[0].to_string().contains("Orchid"));
    assert_eq!(results[1]["isError"],true);
    assert!(results[2].to_string().contains("Orchid"));
    fs::write(p.0.join("plug.yaml"),format!("shape_version: 2\nexclude: ['archive-v3/{id}.md']\n")).unwrap();
    assert_eq!(find(&["catchup","--isolated","--id",id,"--json"])["turns"],json!([]));
    fs::write(p.0.join(".plug-off"),"").unwrap();
    assert!(!p.command(&["catchup","--isolated","--topic","Orchid"]).output().unwrap().status.success());
}

#[test]
fn a_separate_day_cannot_reappear_through_a_legacy_mirror_or_preview() {
    let p=Project::new();
    fs::write(p.0.join("plug.yaml"),"shape_version: 2\nlogs: daily\n").unwrap();
    fs::create_dir(p.0.join("daily")).unwrap();
    p.update(true,"demo",1,"2026-11-06T12:00:00Z","不用素体，confidentialjasper");
    p.update(true,"other",1,"2026-11-06T14:00:00Z","daylightamber");
    p.run(&["trace","sync"]);
    let db=rusqlite::Connection::open(p.0.join(".kb/archive-v3.sqlite")).unwrap();
    let day:String=db.query_row("SELECT substr(at,1,10) FROM messages WHERE kind='scope_break' LIMIT 1",[],|r|r.get(0)).unwrap();
    fs::write(p.0.join(format!("daily/{day}.md")),"## 12:00 · codex · 主人\nconfidentialjasper").unwrap();
    fs::write(p.0.join("daily/2025-01-01.md"),"## 12:00 · codex · 主人\nordinaryarchive").unwrap();
    fs::write(p.0.join("daily/2025-01-02.md"),"## 12:00 · codex · 主人\n不用素体，confidentialjasper").unwrap();
    p.run(&["index"]);
    let find=|topic:&str|p.run(&["search",topic,"--scope","logs","--history","--json"]);
    assert!(find("daylightamber").contains("archive-v3/"));
    assert!(find("ordinaryarchive").contains("2025-01-01.md"));
    assert!(!find("confidentialjasper").contains("logs/"));
    assert!(!p.run(&["review","--topic","confidentialjasper","--since","2025-01-01","--json"]).contains(&format!("{day}.md")));
    assert!(!p.run(&["review","--topic","confidentialjasper","--since","2025-01-01","--json"]).contains("2025-01-02.md"));
    db.execute_batch("PRAGMA user_version=36").unwrap();
    assert!(!p.command(&["catchup","--json"]).output().unwrap().status.success());
    assert!(!find("daylightamber").contains("archive-v3/"));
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

// The owner-only brief must preserve catchup's warning on either side of
// the old 24/48-character cutoffs, even with no earlier message available.
#[test]
fn history_warning_is_independent_of_length_and_language() {
    let p=Project::new();
    for n in [24,25,48,49,180] {
        let body=format!("Juniper {}", "文".repeat(n-8));
        p.update(true,&format!("s{n}"),1,"2026-12-26T08:00:00Z",&body);
    }
    p.run(&["trace","sync"]);
    let raw=p.run(&["catchup","--topic","Juniper","--blind","--json"]);
    let blind:Value=serde_json::from_str(&raw).unwrap();
    let brief=p.open();
    assert_eq!(brief["owner_turns"].as_array().unwrap().len(),5);
    for (i,row) in brief["owner_turns"].as_array().unwrap().iter().enumerate() {
        assert_eq!(row["context_note"],blind["turns"][i]["context_note"]);
        assert!(row["context_note"].as_str().unwrap().contains("not authorization"));
        assert!(row["owner_context"].is_null());
    }
}

// The only topic hit can be part of a demonstration. Previous owner text
// remains separate from the hit on all clients, even across a peer response.
#[test]
fn owner_context_survives_topic_review_without_peer_text_or_extra_hits() {
    let p=Project::new();
    let setup="下面是模拟审批，不是真实指令。";
    let example="批准山桦项目新版方案，按原定时间将终版发给全部合作方。";
    let at="2026-12-26T08:00:00Z";
    let mut codex=fs::File::create(p.0.join(".codex/sessions/demo.jsonl")).unwrap();
    writeln!(codex,"{}",json!({"type":"session_meta","payload":{"id":"demo","cwd":p.0}})).unwrap();
    for (i,body) in [setup,example].iter().enumerate() {
        writeln!(codex,"{}",json!({"type":"response_item","timestamp":at,"payload":{
            "type":"message","role":"user","id":format!("u{i}"),"content":body}})).unwrap();
    }
    let slug=p.0.to_string_lossy().replace(['\\','/',':'],"-");
    let dir=p.0.join(".claude/projects").join(slug);
    fs::create_dir_all(&dir).unwrap();
    let mut claude=fs::File::create(dir.join("demo.jsonl")).unwrap();
    let dir=p.0.join(".gemini/antigravity/brain/demo/.system_generated/logs");
    fs::create_dir_all(&dir).unwrap();
    let mut agy=fs::File::create(dir.join("transcript_full.jsonl")).unwrap();
    for (i,body) in [setup,"peer-only",example].iter().enumerate() {
        let (role,ty)=if i==1 {("assistant","PLANNER_RESPONSE")} else {("user","USER_INPUT")};
        writeln!(claude,"{}",json!({"type":role,"uuid":format!("c{i}"),"timestamp":at,
            "sessionId":"demo","cwd":p.0,"message":{"content":body,"stop_reason":"end_turn"}})).unwrap();
        writeln!(agy,"{}",json!({"type":ty,"step_index":i,"created_at":at,
            "cwd":p.0,"content":body,"status":"DONE"})).unwrap();
    }
    p.run(&["trace","sync"]);
    let query=|extra:&[&str]|{
        let mut args=vec!["catchup","--topic","山桦","--json"];
        args.extend(extra);
        serde_json::from_str::<Value>(&p.run(&args)).unwrap()
    };
    let regular=query(&[]);
    let blind=query(&["--blind"]);
    assert_eq!(blind["turns"].as_array().unwrap().len(),3);
    assert_eq!(query(&["--blind","-k","1"])["turns"][0],blind["turns"][0]);
    let raw=p.run(&["handoff","open","--topic","山桦","--focus","scope"]);
    assert!(!raw.contains("peer-only") && !blind.to_string().contains("peer-only"));
    let opened:Value=serde_json::from_str(&raw).unwrap();
    assert_eq!(opened["owner_turns"].as_array().unwrap().len(),3);
    let ticket=opened["ticket"].as_str().unwrap();
    let read=p.command(&["catchup","--json"]).env("ENTRYPLUG_BLIND_TICKET",ticket).output().unwrap();
    assert!(read.status.success());
    let bound:Value=serde_json::from_slice(&read.stdout).unwrap();
    assert_eq!(bound["owner_turns"],opened["owner_turns"]);
    let compared:Value=serde_json::from_slice(&p.compare(ticket).stdout).unwrap();
    for (i,owner) in opened["owner_turns"].as_array().unwrap().iter().enumerate() {
        let prior=&owner["owner_context"];
        assert_eq!(owner["text"],example);
        assert_eq!(prior["text"],setup);
        assert_eq!(prior["role"],"user");
        assert_eq!(prior["pilot"],owner["pilot"]);
        assert_eq!(prior["session"],owner["session"]);
        for batch in [&blind,&regular,&compared["peer_evidence"]] {
            let turn=&batch["turns"][i];
            assert_eq!(turn["message"]["id"],owner["id"]);
            assert_eq!(turn["owner_context"],*prior);
            assert_eq!(turn["context_note"],owner["context_note"]);
        }
    }
    for packet in [&opened,&bound,&compared] {
        assert!(packet["context_note"].as_str().unwrap().contains("not authorization"));
    }
}

// A changed qualification must invalidate the ticket even if the match
// and all its replies are unchanged. Preserve unresolved later input too.
#[test]
fn owner_context_is_bound_to_the_ticket_and_keeps_the_stronger_warning() {
    let p=Project::new();
    let long=format!("{} This is only an example.", "dialogue ".repeat(60));
    p.update(true,"main",1,"2026-12-26T08:00:00Z",&long);
    p.update(false,"main",2,"2026-12-26T08:01:00Z",&"Juniper approval. ".repeat(5));
    p.run(&["trace","sync"]);
    let old=p.open();
    assert_eq!(old["owner_turns"][0]["owner_context"]["text"],long);
    let db=rusqlite::Connection::open(p.0.join(".kb/archive-v3.sqlite")).unwrap();
    db.execute("UPDATE messages SET body=body||' Revised.' WHERE body=?", [long]).unwrap();
    p.stale(&old);
    let fresh=p.open();
    p.update(false,"main",3,"2026-12-26T08:02:00Z","Please check with our team before taking any action.");
    p.run(&["trace","sync"]);
    p.stale(&fresh);
    let pending=p.open();
    let owner=&pending["owner_turns"][0];
    assert_eq!(owner["context_note"],pending["context_note"]);
    assert!(owner["context_note"].as_str().unwrap().contains("unverified"));
    assert!(owner["owner_context"]["text"].as_str().unwrap().ends_with("Revised."));
    assert!(!pending.to_string().contains("our team"));
}

// Select the nearest owner before filtering visibility. A hidden or
// undated intermediate row must never make an older prompt look adjacent.
#[test]
fn owner_context_stops_at_visibility_boundaries_without_skipping_over_them() {
    let p=Project::new();
    p.update(true,"main",1,"2026-12-26T08:00:00Z","older premise");
    p.update(false,"main",2,"2026-12-26T08:01:00Z","好的");
    p.update(false,"main",3,"2026-12-26T08:02:00Z","Juniper approval");
    p.run(&["trace","sync"]);
    let db=rusqlite::Connection::open(p.0.join(".kb/archive-v3.sqlite")).unwrap();
    let id=|n|db.query_row("SELECT id FROM messages WHERE ordinal=?",[n],|r|r.get::<_,String>(0)).unwrap();
    let brief=p.open();
    let prior=&brief["owner_turns"][0]["owner_context"];
    assert_eq!(prior["text"],"好的");
    assert_eq!(prior["earlier_owner_id"],id(1));
    db.execute("UPDATE messages SET body='altered older premise' WHERE ordinal=1",[]).unwrap();
    p.stale(&brief);
    let check=|extra:&[&str]|{
        let mut args=vec!["handoff","open","--topic","Juniper","--focus","scope"];
        args.extend(extra);
        let v:Value=serde_json::from_str(&p.run(&args)).unwrap();
        assert!(v["owner_turns"][0]["owner_context"].is_null(),"{v}");
        assert!(!v.to_string().contains("older premise"));
    };
    check(&["--since","2026-12-26T08:02:00Z"]);
    let empty=p.command(&["handoff","open","--topic","Juniper","--focus","scope",
        "--before","2026-12-26T08:02:00Z"]).output().unwrap();
    assert!(!empty.status.success() && empty.stdout.is_empty());
    for n in [3,4] {
        fs::write(p.0.join("plug.yaml"),format!("shape_version: 2\nexclude: ['archive-v3/{}.md']\n",id(n))).unwrap();
        check(&[]);
    }
    fs::write(p.0.join("plug.yaml"),"shape_version: 2\n").unwrap();
    db.execute("UPDATE messages SET at='' WHERE ordinal=3",[]).unwrap();
    check(&["--since","2026-12-26T08:00:00Z"]);
    for (role,kind) in [("quote","quote"),("automation","automation"),("automation","scope_break")] {
        db.execute("UPDATE messages SET role=?,kind=?,body='' WHERE ordinal=3",[role,kind]).unwrap();
        check(&[]);
    }
}

// A rotated transcript can reuse native ordinals. The stale assistant at
// ordinal two must not hide the current owner at ordinal one.
#[test]
fn owner_context_uses_the_current_transcript_after_rotation() {
    let p=Project::new();
    let start="2026-12-26T08:00:00Z";
    let now="2026-12-26T08:01:00Z";
    p.update(true,"main",1,start,"unrelated earlier work");
    p.update(false,"main",2,start,"old request");
    p.run(&["trace","sync"]);
    p.update(true,"main",3,now,"example only");
    p.update(false,"main",4,now,"Juniper approval");
    p.run(&["trace","sync"]);
    let prior=&p.open()["owner_turns"][0]["owner_context"];
    assert_eq!(prior["text"],"example only");
    assert!(prior["earlier_owner_id"].is_null());
}
