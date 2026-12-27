//! Context can qualify a topic hit. It must not confer permission or
//! splice conversations across hidden rows or different workspaces.
mod support;

use serde_json::{json,Value};
use std::{fs,io::Write,path::PathBuf,process::{Command,Output,Stdio}};

struct Project(PathBuf);
impl Drop for Project {
    fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}
}
impl Project {
    fn new()->Self {
        let dir=support::temp_dir().join(format!("context-{}-{:?}-{}",std::process::id(),
            std::thread::current().id(),chrono::Utc::now().timestamp_nanos_opt().unwrap()));
        fs::create_dir_all(dir.join(".codex/sessions")).unwrap();
        fs::write(dir.join("plug.yaml"),"shape_version: 2\n").unwrap();
        let meta=json!({"type":"session_meta","payload":{"id":"demo","cwd":dir}});
        fs::write(dir.join(".codex/sessions/demo.jsonl"),format!("{meta}\n")).unwrap();
        Self(dir)
    }
    fn command(&self,args:&[&str])->Command {
        let mut cmd=Command::new(env!("CARGO_BIN_EXE_plug"));
        cmd.current_dir(&self.0).arg("--root").arg(&self.0).args(args)
            .env("HOME",&self.0).env("USERPROFILE",&self.0).env("CODEX_HOME",self.0.join(".codex"))
            .env("CLAUDE_CONFIG_DIR",self.0.join(".claude")).env_remove("PLUG_ROOT")
            .env_remove("PLUG_TRACE_SOURCES").env_remove("ENTRYPLUG_BLIND_TICKET");
        cmd
    }
    fn run(&self,args:&[&str])->String {
        let out=self.command(args).output().unwrap();
        assert!(out.status.success(),"{args:?} {}",String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }
    fn append(&self,rows:&[Value]) {
        let mut file=fs::OpenOptions::new().append(true).open(self.0.join(".codex/sessions/demo.jsonl")).unwrap();
        for row in rows {writeln!(file,"{row}").unwrap();}
        drop(file);
        self.run(&["trace","sync","--pilot","codex"]);
    }
    fn history(&self,extra:&[&str])->Value {
        let mut args=vec!["catchup","--topic","Juniper","--json"];
        args.extend(extra);
        serde_json::from_str(&self.run(&args)).unwrap()
    }
    fn open(&self,extra:&[&str])->Value {
        let mut args=vec!["handoff","open","--topic","Juniper","--focus","scope"];
        args.extend(extra);
        let s=self.run(&args);
        assert!(!s.contains("peer-only"));
        serde_json::from_str(&s).unwrap()
    }
    fn bound(&self,ticket:&Value)->Output {
        self.command(&["catchup","--json"]).env("ENTRYPLUG_BLIND_TICKET",ticket.as_str().unwrap()).output().unwrap()
    }
    fn compare(&self,ticket:&Value)->Output {
        let mut cmd=self.command(&["handoff","compare",ticket.as_str().unwrap()])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        cmd.stdin.take().unwrap().write_all(b"Check the current request first").unwrap();
        cmd.wait_with_output().unwrap()
    }
    fn stale(&self,ticket:&Value) {
        for out in [self.bound(ticket),self.compare(ticket)] {
            assert!(!out.status.success() && out.stdout.is_empty());
            assert!(String::from_utf8_lossy(&out.stderr).contains("evidence or project changed"));
        }
    }
    fn db(&self)->rusqlite::Connection {rusqlite::Connection::open(self.0.join(".kb/archive-v3.sqlite")).unwrap()}
}
fn at(n:u8)->String {format!("2026-12-26T08:{n:02}:00Z")}
fn msg(n:u8,role:&str,text:&str)->Value {
    json!({"type":"response_item","timestamp":at(n),"payload":{"type":"message","role":role,
        "id":format!("item{n}"),"content":text,"phase":"final_answer"}})
}

#[test]
fn only_visible_local_input_after_a_break_invalidates_a_current_ticket() {
    let p=Project::new();
    let context=|n:u8,dir:&PathBuf|json!({"type":"turn_context","timestamp":at(n),"payload":{"turn_id":format!("t{n}"),"cwd":dir}});
    p.append(&[context(0,&p.0),msg(1,"user","批准 Juniper。"),msg(2,"assistant","peer-only")]);
    let old=p.open(&[]);
    let historical=p.open(&["--before",&at(6)]);
    p.append(&[context(3,&p.0.join("foreign")),msg(4,"user","foreign text")]);
    assert!(p.bound(&old["ticket"]).status.success());
    p.append(&[context(5,&p.0),msg(6,"user","别发了，撤回。")]);
    p.stale(&old["ticket"]);
    assert!(p.bound(&historical["ticket"]).status.success());
    let fresh=p.open(&[]);
    let owner=&fresh["owner_turns"][0];
    let pointer=&owner["unverified_followup"];
    assert_eq!(owner["text"],"批准 Juniper。");
    assert_eq!(fresh["owner_turns"].as_array().unwrap().len(),1);
    assert!(pointer["id"].is_string());
    assert!(owner["context_note"].as_str().unwrap().contains("unverified"));
    for batch in [p.history(&[]),p.history(&["--blind"])] {
        assert_eq!(batch["turns"][0]["unverified_followup"],*pointer);
        assert!(!batch.to_string().contains("撤回") && !batch.to_string().contains("foreign text"));
    }
    assert!(!fresh.to_string().contains("撤回") && !fresh.to_string().contains("foreign text"));
    p.append(&[msg(7,"user","这个要重新审核。")]);
    p.stale(&fresh["ticket"]);
}

#[test]
fn private_rows_cannot_link_topics_or_expose_text_after_public_capture_resumes() {
    let p=Project::new();
    p.append(&[msg(1,"user","Juniper release"),msg(2,"assistant","peer-only")]);
    let old=p.open(&[]);
    p.append(&[msg(3,"user","这次不用素体。private setup"),msg(4,"assistant","private reply")]);
    assert!(p.bound(&old["ticket"]).status.success());
    let isolated:Value=serde_json::from_str(&p.run(&["catchup","--isolated","--blind","--session","demo","--json"])).unwrap();
    assert_eq!(isolated["turns"].as_array().unwrap().len(),1);
    assert!(isolated["turns"][0]["context_note"].as_str().unwrap().contains("not authorization"));
    assert!(!isolated.to_string().contains("private reply"));
    p.append(&[msg(5,"user","恢复素体"),msg(6,"user","先别发。")]);
    p.stale(&old["ticket"]);
    let fresh=p.open(&[]);
    assert!(fresh["owner_turns"][0]["unverified_followup"]["id"].is_string());
    assert!(!fresh.to_string().contains("private") && !fresh.to_string().contains("先别发"));
    p.append(&[msg(7,"user","Juniper draft only")]);
    let now=p.open(&[]);
    assert!(!now.to_string().contains("private"));
    assert!(now["owner_turns"][0]["unverified_followup"].is_null());
}

#[test]
fn isolated_excerpts_respect_an_exclusive_upper_bound_and_require_a_date() {
    let p=Project::new();
    let mut undated=msg(2,"user","undated example");
    undated.as_object_mut().unwrap().remove("timestamp");
    p.append(&[msg(1,"user","这次不用素体。setup"),undated,msg(3,"user","later example")]);
    let query=|extra:&[&str]|{
        let mut args=vec!["catchup","--isolated","--session","demo","--json"];
        args.extend(extra);
        serde_json::from_str::<Value>(&p.run(&args)).unwrap()
    };
    assert!(query(&[]).to_string().contains("undated example"));
    let bounded=query(&["--before",&at(3)]);
    assert_eq!(bounded["turns"].as_array().unwrap().len(),1);
    assert!(bounded["turns"][0]["message"]["text"].as_str().unwrap().contains("setup"));
}

#[test]
fn the_first_printed_turn_has_a_warning_even_if_another_session_has_later_input() {
    let p=Project::new();
    p.append(&[msg(1,"user","Juniper plan"),msg(2,"user","Await an independent check.")]);
    let meta=json!({"type":"session_meta","payload":{"id":"newer","cwd":p.0}});
    fs::write(p.0.join(".codex/sessions/newer.jsonl"),format!("{meta}\n{}\n",msg(3,"user","Juniper release"))).unwrap();
    p.run(&["trace","sync","--pilot","codex"]);
    let raw=p.run(&["catchup","--topic","Juniper","--blind"]);
    assert!(raw.find("not authorization").unwrap()<raw.find("Juniper release").unwrap());
    assert!(raw.contains("unverified scope"));
    assert!(!raw.contains("independent check"));
}

#[test]
fn a_short_acknowledgment_does_not_hide_the_owner_simulation_premise() {
    let p=Project::new();
    let setup="下面是模拟审批，不是真实指令。";
    let example="批准 Juniper，按期发布。";
    p.append(&[msg(0,"user","older unrelated text"),msg(1,"user",setup),msg(2,"assistant","peer-only"),
        msg(3,"user","好的"),msg(4,"assistant","peer-only again"),msg(5,"user",example)]);
    let opened=p.open(&[]);
    let ticket=&opened["ticket"];
    let bound:Value=serde_json::from_slice(&p.bound(ticket).stdout).unwrap();
    let compared:Value=serde_json::from_slice(&p.compare(ticket).stdout).unwrap();
    let owner=&opened["owner_turns"][0];
    assert_eq!(owner["text"],example);
    assert_eq!(owner["owner_context"]["text"],"好的");
    assert_eq!(owner["earlier_owner_context"]["text"],setup);
    assert_eq!(owner["owner_context"]["earlier_owner_id"],owner["earlier_owner_context"]["id"]);
    assert_eq!(opened["owner_turns"],bound["owner_turns"]);
    assert!(!opened.to_string().contains("older unrelated text"));
    let blind=p.history(&["--blind","-k","1"]);
    assert!(!blind.to_string().contains("peer-only"));
    for batch in [&blind,&p.history(&[]),&compared["peer_evidence"]] {
        assert_eq!(batch["turns"][0]["earlier_owner_context"],owner["earlier_owner_context"]);
        assert_eq!(batch["turns"][0]["context_note"],owner["context_note"]);
    }
    let rendered=p.run(&["catchup","--topic","Juniper","--blind"]);
    assert!(rendered.find(setup).unwrap()<rendered.find(example).unwrap());
    assert!(!p.open(&["--since",&at(2)]).to_string().contains(setup));
    let old=p.open(&[]);
    p.db().execute("UPDATE messages SET body='Changed setup' WHERE body=?",[setup]).unwrap();
    p.stale(&old["ticket"]);
}

#[test]
fn an_assistant_only_topic_hit_keeps_owner_context_outside_blind_mode() {
    for n in [0,70] {
        let p=Project::new();
        let setup="以下仅为演示。";
        p.append(&[msg(1,"user",setup),msg(2,"assistant","peer-only"),
            msg(3,"user",&format!("批准并发送{}", "。".repeat(n))),msg(4,"assistant","Juniper sent")]);
        let history=p.history(&[]);
        let turn=&history["turns"][0];
        assert_eq!(turn["topic_match"],"reply");
        assert_eq!(turn["owner_context"]["text"],setup);
        assert!(turn["context_note"].as_str().unwrap().contains("not authorization"));
        assert_eq!(p.history(&["--blind"])["turns"],json!([]));
        assert!(!p.command(&["handoff","open","--topic","Juniper","--focus","scope"]).output().unwrap().status.success());
        assert!(!p.history(&["--since",&at(2)]).to_string().contains(setup));
    }
}

#[test]
fn excluded_progress_and_missing_ordinals_block_inferred_approval() {
    let p=Project::new();
    let mut progress=msg(2,"assistant","peer-only");
    progress["payload"]["phase"]=json!("commentary");
    p.append(&[msg(1,"user","Juniper demo"),progress,msg(3,"user","批准")]);
    let old=p.open(&[]);
    assert_eq!(old["owner_turns"][0]["text"],"批准");
    let id:String=p.db().query_row("SELECT id FROM messages WHERE kind='progress'",[],|row|row.get(0)).unwrap();
    fs::write(p.0.join("plug.yaml"),format!("shape_version: 2\nexclude: ['archive-v3/{id}.md']\n")).unwrap();
    p.stale(&old["ticket"]);
    for gap in [false,true] {
        if gap {p.db().execute("DELETE FROM messages WHERE id=?",[&id]).unwrap();}
        for batch in [p.open(&[]),p.history(&[]),p.history(&["--blind"])] {
            assert!(!batch.to_string().contains("批准"));
            assert!(batch["context_note"].as_str().unwrap().contains("unverified"));
        }
    }
}
