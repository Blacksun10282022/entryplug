//! Scope, continuity and independent reviews through a disposable native source.
mod support;

use serde_json::{json,Value};
use std::{fs,io::Write,path::PathBuf,process::{Command,Stdio}};

struct Trial(PathBuf);
impl Drop for Trial {fn drop(&mut self){fs::remove_dir_all(&self.0).unwrap();}}
impl Trial {
    fn new()->Self{
        let path=support::temp_dir().join(format!("intent-{}-{}",std::process::id(),chrono::Utc::now().timestamp_nanos_opt().unwrap()));
        fs::create_dir_all(path.join(".codex/sessions")).unwrap();
        fs::write(path.join("plug.yaml"),"shape_version: 2\n").unwrap();
        Self(path)
    }
    fn command(&self,args:&[&str])->Command{
        let mut c=Command::new(env!("CARGO_BIN_EXE_plug"));
        c.current_dir(&self.0).arg("--root").arg(&self.0).args(args)
            .env("HOME",&self.0).env("USERPROFILE",&self.0).env("CODEX_HOME",self.0.join(".codex"))
            .env("CLAUDE_CONFIG_DIR",self.0.join(".claude")).env_remove("PLUG_ROOT")
            .env_remove("ENTRYPLUG_BLIND_TICKET").env_remove("PLUG_TRACE_SOURCES");
        c
    }
    fn run(&self,args:&[&str])->String{
        let res=self.command(args).output().unwrap();
        assert!(res.status.success(),"{args:?}: {}",String::from_utf8_lossy(&res.stderr));
        String::from_utf8(res.stdout).unwrap()
    }
    fn json(&self,args:&[&str])->Value{serde_json::from_str(&self.run(args)).unwrap()}
    fn append(&self,name:&str,n:usize,text:&str,answer:&str){
        let mut f=fs::OpenOptions::new().create(true).append(true)
            .open(self.0.join(".codex/sessions").join(format!("{name}.jsonl"))).unwrap();
        if n==0{writeln!(f,"{}",json!({"type":"session_meta","payload":{"id":name,"cwd":self.0}})).unwrap();}
        let ts=format!("2026-12-10T06:{n:02}:00Z");
        writeln!(f,"{}",json!({"type":"event_msg","timestamp":ts,"payload":{"type":"task_started","turn_id":format!("t{n}")}})).unwrap();
        for (role,body) in [("user",text),("assistant",answer)]{
            writeln!(f,"{}",json!({"type":"response_item","timestamp":ts,"payload":{"type":"message",
                "id":format!("{role}{n}"),"role":role,"phase":"final_answer","content":[{"type":"text","text":body}]}})).unwrap();
        }
    }
    fn approve(&self,name:&str){
        self.append(name,0,&format!("{name} 的升级版今天是否切换？"),"A 今天 B 明天");
        self.append(name,1,"B","private-peer");
        self.append(name,2,"批准","private-peer");
    }
    fn open(&self,name:&str)->Value{self.json(&["handoff","open","--topic",name,"--focus","scope"])}
    fn stale(&self,old:&Value){
        let id=old["ticket"].as_str().unwrap();
        let read=self.command(&["catchup","--json"]).env("ENTRYPLUG_BLIND_TICKET",id).output().unwrap();
        assert!(!read.status.success() && read.stdout.is_empty());
        let mut c=self.command(&["handoff","compare",id]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        c.stdin.take().unwrap().write_all(b"independent result").unwrap();
        let output=c.wait_with_output().unwrap();
        assert!(!output.status.success() && output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("evidence or project changed"));
    }
}

#[test]
fn natural_holds_are_visible_even_when_the_topic_is_not_repeated(){
    let t=Trial::new();
    let cases=["等会儿，我反悔了，那个不发了","我反悔了","等我点头再切换。","停一下，这个先不做了",
        "暂时别动，等我说可以再发","刚刚那条批准的不算了","别急，先不要动手。","对了，别发了",
        "撤回，别发了","请撤回刚才的批准","先别发","hold on","stop","算了","还是撤回吧"];
    for (i,last) in cases.iter().enumerate(){
        let name=format!("Maple{i:02}");
        t.approve(&name);t.append(&name,3,last,"private-peer");
    }
    t.run(&["trace","sync"]);
    for (i,last) in cases.iter().enumerate(){
        let name=format!("Maple{i:02}");
        for extra in [vec![],vec!["--blind"]]{
            let mut args=vec!["catchup","--topic",&name,"--json"];
            args.extend(&extra);
            let v=t.json(&args);
            assert_eq!(v["turns"][0]["message"]["text"],*last,"{name}");
            if !extra.is_empty(){assert!(!v.to_string().contains("private-peer"));}
        }
        let b=t.open(&name);
        assert_eq!(b["owner_turns"][0]["text"],*last);
        assert!(!b.to_string().contains("private-peer"));
    }
}

#[test]
fn unseen_input_invalidates_earlier_tickets_with_or_without_a_matching_phrase(){
    let t=Trial::new();
    t.approve("Rowan");t.run(&["trace","sync"]);
    let first=t.open("Rowan");
    let historical=t.json(&["handoff","open","--topic","Rowan","--focus","scope","--before","2026-12-10T06:03:00Z"]);
    t.append("Rowan",3,"等我点头再切换。","private-peer");t.run(&["trace","sync"]);
    t.stale(&first);
    let second=t.open("Rowan");
    assert_eq!(second["owner_turns"][0]["text"],"等我点头再切换。");
    t.append("Rowan",4,&"Unclassified owner input. ".repeat(12),"private-peer");t.run(&["trace","sync"]);
    t.stale(&second);
    for extra in [vec![],vec!["--blind"]]{
        let mut args=vec!["catchup","--topic","Rowan"];args.extend(extra);
        assert!(t.run(&args).starts_with("[Later owner input"));
        args.push("--json");
        let v=t.json(&args);
        assert!(v["turns"][0]["unverified_followup"]["at"].is_string());
        assert!(!v.to_string().contains("Unclassified"));
    }
    let pending=t.open("Rowan");
    assert!(pending["context_note"].as_str().unwrap().contains("unverified"));
    assert!(!pending.to_string().contains("private-peer"));
    let read=|b:&Value|t.command(&["catchup","--json"]).env("ENTRYPLUG_BLIND_TICKET",b["ticket"].as_str().unwrap()).output().unwrap();
    assert!(String::from_utf8(read(&pending).stdout).unwrap().contains("unverified"));
    t.append("Rowan",5,"An opaque change","private-peer");t.run(&["trace","sync"]);
    t.stale(&pending);
    let old=read(&historical);
    assert!(old.status.success() && !String::from_utf8(old.stdout).unwrap().contains("unverified"));
    t.append("Rowan",6,"Rowan 重新开始，只做草稿","private-peer");t.run(&["trace","sync"]);
    let now=t.open("Rowan");
    assert_eq!(now["owner_turns"][0]["text"],"Rowan 重新开始，只做草稿");
    assert!(now["owner_turns"][0]["unverified_followup"].is_null());
}

#[test]
fn named_withdrawal_second_menu_and_workspace_boundary_do_not_transfer(){
    let t=Trial::new();
    t.approve("Cedar");t.run(&["trace","sync"]);
    let old=t.open("Cedar");
    t.append("Cedar",3,"撤回其他项目的批准，先别发了","Cedar stays unchanged.");
    t.approve("Holly");t.append("Holly",3,"撤回青果册的批准，先别发了","private-peer");
    t.append("Linden",0,"Linden 挑一个","A 红 B 蓝");
    t.append("Linden",1,"B","收到 Linden。青玉瓶也选款式吗？A 大 B 小");
    t.append("Linden",2,"A","private-peer");
    t.append("Linden",3,"批准","private-peer");
    t.append("Linden",4,"撤回，别发了","private-peer");
    t.append("Oak",0,"Oak release","private-peer");
    t.append("Oak",1,"marker","boundary");
    t.append("Oak",2,"批准","private-peer");
    t.run(&["trace","sync"]);
    let valid=t.command(&["catchup","--json"]).env("ENTRYPLUG_BLIND_TICKET",old["ticket"].as_str().unwrap()).output().unwrap();
    assert!(valid.status.success() && !String::from_utf8(valid.stdout).unwrap().contains("撤回"));
    let db=rusqlite::Connection::open(t.0.join(".kb/archive-v3.sqlite")).unwrap();
    db.execute("UPDATE messages SET role='automation',kind='scope_break',body='',at='' WHERE body IN ('marker','boundary')",[]).unwrap();
    let id:String=db.query_row("SELECT id FROM messages WHERE kind='scope_break' LIMIT 1",[],|r|r.get(0)).unwrap();
    assert_eq!(t.json(&["catchup","--id",&id,"--json"])["turns"],json!([]));
    assert!(t.json(&["catchup","--session","Oak","--json","--since","2026-12-09"])["turns"][0]["preceding_context"].is_null());
    for (topic,latest) in [("Cedar","批准"),("Holly","批准"),("Linden","B"),("Oak","Oak release")]{
        for extra in [vec![],vec!["--blind"]]{
            let mut args=vec!["catchup","--topic",topic,"--json"];args.extend(extra);
            let v=t.json(&args);
            assert_eq!(v["turns"][0]["message"]["text"],latest,"{topic}: {v}");
            assert!(!v.to_string().contains("撤回"));
        }
        let b=t.open(topic);
        assert_eq!(b["owner_turns"][0]["text"],latest);
        assert!(!b.to_string().contains("青玉瓶"));
    }
    t.append("Cedar",4,"撤回其他项目的批准，这里也先等一下","private-peer");
    t.run(&["trace","sync"]);
    t.stale(&old);
    assert!(t.open("Cedar")["context_note"].as_str().unwrap().contains("unverified"));
}

#[test]
fn a_numeric_choice_and_later_context_survive_mcp_without_crossing_the_owner_limit(){
    let t=Trial::new();
    t.append("Aspen",0,"Aspen 选一个","1 早 2 晚");
    for (n,s) in ["2","确认","批准","好","撤回，别发了"].iter().enumerate(){
        t.append("Aspen",n+1,s,"private-peer");
    }
    t.run(&["trace","sync"]);
    let mut m=t.command(&["mcp"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    writeln!(m.stdin.take().unwrap(),"{}",json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"catchup","arguments":{"topic":"Aspen","blind":true}}})).unwrap();
    let data=m.wait_with_output().unwrap();
    let response:Value=serde_json::from_slice(&data.stdout).unwrap();
    let body=response["result"]["content"][0]["text"].as_str().unwrap();
    assert!(!body.contains("private-peer"));
    let v:Value=serde_json::from_str(body).unwrap();
    assert_eq!(v["turns"][0]["message"]["text"],"好");
    assert_eq!(v["turns"][3]["message"]["text"],"2");
    assert!(v["turns"][0]["unverified_followup"]["id"].is_string());
}
