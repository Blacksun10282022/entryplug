//! End-to-end tests for handoffs and reporting across file boundaries.
use super::*;
use chrono::{Duration, Local};

const A: &str = "self/records/window-a.md";
const B: &str = "self/records/window-b.md";
struct Sandbox(PathBuf);
impl Drop for Sandbox {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
}
impl Sandbox {
    fn new() -> Self {
        let root = mktemp("recovery");
        copy_dir(&repo_root().join("example-tool"), &root);
        fs::create_dir_all(root.join(".kb")).unwrap();
        Self(root)
    }
    fn call(&self, args: &[&str], msg: Value) -> String {
        let result = run_plug(&self.0, args, Some(&msg.to_string()), &[], &[]);
        assert!(result.status.success(), "{args:?}: {}", String::from_utf8_lossy(&result.stderr));
        String::from_utf8(result.stdout).unwrap()
    }
    fn event(&self, which: &str, id: &str, mut data: Value) -> String {
        data["cwd"] = json!(&self.0);
        data["session_id"] = json!(id);
        data["hook_event_name"] = json!(which);
        if which == "SessionStart" {
            data["source"] = json!("compact");
            return self.call(&["gate","precompact","--emit"], data)
        }
        let phase = match which {
            "PreToolUse" => "pretool", "PostToolUse" => "posttool", "UserPromptSubmit" => "prompt", _ => "precompact"
        };
        self.call(&["gate",phase], data)
    }
    fn write(&self, id: &str, path: &str, label: &str) {
        let text = format!("---\nkind: note\ntool: none\nsituation: {label}\nverdict: test\n---\n");
        let msg = json!({"tool_name":"Write","tool_input":{"file_path":self.0.join(path),"content":&text}});
        self.event("PreToolUse", id, msg.clone());
        fs::write(self.0.join(path), text).unwrap();
        self.event("PostToolUse", id, msg);
    }
    fn save(&self, id: &str) -> String { self.event("PreCompact",id,json!({})) }
    fn resume(&self, id: &str) -> String { self.event("SessionStart",id,json!({})) }
    fn review(&self) -> Value {
        serde_json::from_str(&self.call(&["review","--since","7d","--json"],json!({}))).unwrap()
    }
    fn log(&self, name: &str, data: &[Value]) {
        fs::write(self.0.join(".kb").join(name),data.iter().map(|x| format!("{x}\n")).collect::<String>()).unwrap()
    }
}
fn stats(j: &Value) -> [u64;4] {
    ["search_calls","zero_hits","quote_checks","quote_reject"].map(|key|j["observability"][key].as_u64().unwrap())
}
fn event(days: i64, name: &str) -> Value {
    json!({"ts":(Local::now().date_naive()-Duration::days(days)).format("%Y-%m-%dT00:00:00").to_string(),"event":name})
}
#[test]
fn pins_follow_each_conversation_in_both_directions() {
    let r = Sandbox::new();
    r.write("a",A,"first task");
    assert!(r.save("a").contains(A));
    r.write("b",B,"second task");
    assert!(r.save("b").contains(B));
    assert!(r.resume("a").contains(A), "B replaced A on resume");
    assert!(r.save("a").contains(A), "A saved B just because B was newer");
    r.write("a",A,"updated A");
    assert!(r.save("b").contains(B));
    assert!(r.save("a").contains("updated A"));
    // Coexisting tasks and simultaneous writes.
    let r = &r;
    thread::scope(|s| for (id,path) in [("a",A),("b",B)] {
        s.spawn(move || for _ in 0..3 {assert!(r.save(id).contains(path) && r.resume(id).contains(path))});
    });
}
#[test]
fn missing_ids_historical_edits_and_changed_files_never_invent_a_task() {
    let r = Sandbox::new();
    r.write("a",A,"unrelated task");
    fs::write(r.0.join(".kb/pin.md"),"legacy task").unwrap();
    assert!(!r.resume("b").contains("legacy task"));
    for call in [json!({}), json!({"turn_id":"a"}), json!({"session_id":"  "})] {
        let msg = r.call(&["gate","precompact"],call);
        assert!(!msg.contains("self/records/"),"{msg}");
    }
    r.write("b",A,"past supplement");
    assert!(!r.save("b").contains(A));
    assert!(!r.save("a").contains(A));
    r.event("UserPromptSubmit","b",json!({"prompt":format!("@pin {A}")}));
    assert!(r.save("b").contains(A));
    assert!(!r.save("a").contains(A));
    r.write("a",B,"second task");
    r.write("a",A,"another supplement");
    assert!(r.save("a").contains(B));
    assert!(!r.resume("b").contains(A));
    r.event("UserPromptSubmit","b",json!({"prompt":format!("@pin {B}")}));
    assert!(r.save("b").contains(B));
    r.event("UserPromptSubmit","b",json!({"prompt":"@pin clear"}));
    assert!(!r.save("b").contains(B));
    fs::remove_file(r.0.join(B)).unwrap();
    assert!(!r.resume("a").contains(B));
}
#[test]
fn legacy_rollover_same_second_and_daily_reports_agree() {
    let r = Sandbox::new();
    let rows = [event(8,"search_call"),event(7,"search_call"),event(4,"zero_hit"),
                event(4,"quote_reject"),event(3,"search_call"),event(2,"quote_pass")];
    r.log("telemetry.jsonl",&rows);
    let original = r.review();
    assert_eq!(stats(&original),[2,1,2,1]);
    r.log("telemetry.jsonl.1",&rows[..4]);
    r.log("telemetry.jsonl",&rows[4..]);
    let split = r.review();
    assert_eq!(stats(&split),stats(&original));
    assert_eq!(split["coverage"]["files"],2);
    assert_eq!(split["coverage"]["complete"],true);
    let name = format!("telemetry.{}.jsonl",&rows[1]["ts"].as_str().unwrap()[..10]);
    r.log(&name,&rows[1..4]);
    r.log("telemetry.jsonl.1",&rows[..1]);
    let three = r.review();
    assert_eq!(stats(&three),stats(&original));
    assert_eq!(three["coverage"]["files"],3);
    assert!(r.call(&["review"],json!({})).contains("Coverage"));
    let otel: Value = serde_json::from_str(&r.call(&["review","--otel"],json!({}))).unwrap();
    assert_eq!(otel["resourceSpans"][0]["scopeSpans"][0]["spans"].as_array().unwrap().len(),5);
}
#[test]
fn incomplete_coverage_and_last_review_are_independent() {
    let r = Sandbox::new();
    r.log("telemetry.jsonl.1",&[event(4,"review_done")]);
    let old = event(4,"review_done")["ts"].clone();
    fs::write(r.0.join(".kb/telemetry.jsonl"),"not a row\n{\"ts\":\"x\",\"event\":\"quote_pass\"}\n").unwrap();
    let report = r.review();
    assert_eq!(report["coverage"]["complete"],false);
    assert_eq!(report["coverage"]["malformed"],2);
    assert_eq!(report["last_review"],old);
    fs::remove_file(r.0.join(".kb/telemetry.jsonl.1")).unwrap();
    assert_eq!(r.review()["last_review"],old);
    r.call(&["review","--mark-reviewed"],json!({}));
    assert!(r.review()["last_review"].as_str().unwrap()>old.as_str().unwrap());
}

#[test]
fn a_codex_patch_uses_stable_identity_not_a_turn_or_another_client() {
    let r = Sandbox::new();
    let sid = "../same-id";
    let data = json!({"turn_id":"one","tool_name":"apply_patch","tool_use_id":"edit-one",
        "tool_input":{"command":format!("*** Begin Patch\n*** Add File: {A}\n+new\n*** End Patch")}});
    r.event("PreToolUse",sid,data.clone());
    fs::write(r.0.join(A),"---\nsituation: from patch\nverdict: test\ntool: none\n---\n").unwrap();
    r.event("PostToolUse",sid,data);
    let save = r.event("PreCompact",sid,json!({"turn_id":"two"}));
    assert!(save.contains(A),"{save}");
    assert!(!r.save(sid).contains(A),"two different clients reused an ID");
    let resume = r.event("SessionStart",sid,json!({"transcript_path":"example/rollout-sample.jsonl"}));
    assert!(resume.contains(A),"{resume}");
    let dir = r.0.join(".kb/pins/codex");
    let file=fs::read_dir(&dir).unwrap().flatten().map(|e|e.path()).find(|p|p.extension().is_some_and(|x|x=="json")).unwrap();
    assert_eq!(file.file_stem().unwrap().len(),64);
    let stale=std::time::SystemTime::now()-std::time::Duration::from_secs(32*86400);
    fs::File::options().write(true).open(&file).unwrap().set_modified(stale).unwrap();
    fs::write(dir.join("unrelated.json"),"unrelated").unwrap();
    r.event("PreCompact","other",json!({"turn_id":"three"}));
    assert!(!file.exists() && dir.join("unrelated.json").exists());
    assert!(!r.event("SessionStart",sid,json!({"turn_id":"four"})).contains(A));
}
#[test]
fn explicit_handoff_is_scoped_and_bad_or_ambiguous_edits_do_not_bind() {
    let r=Sandbox::new();
    r.write("a",A,"sample");
    let agy = |prompt:&str| r.call(&["gate","prompt"],json!({"hookEventName":"PreInvocation","conversationId":"agy1","userPrompt":prompt,"workspacePaths":[&r.0]}));
    assert!(agy(&format!("@pin {A}")).contains("Explicit handoff"));
    assert!(agy("@pin self/RULES.md").contains("No verified handoff"));
    assert!(!r.save("agy1").contains(A));
    let mut edit=json!({"tool_name":"Write","tool_use_id":"one","tool_input":{"file_path":B}});
    r.event("PreToolUse","b",edit.clone());
    fs::copy(r.0.join(A),r.0.join(B)).unwrap();
    edit["tool_use_id"]=json!("two");
    r.event("PostToolUse","b",edit);
    assert!(!r.save("b").contains(B));
    fs::write(r.0.join(".plug-off"),"").unwrap();
    assert!(r.save("a").is_empty() && r.resume("a").is_empty());
}
#[test]
fn rotation_prunes_old_days_preserves_completion_and_reports_real_loss() {
    let r = Sandbox::new();
    let filename = |age| format!("telemetry.{}.jsonl",&event(age,"test")["ts"].as_str().unwrap()[..10]);
    r.log("telemetry.jsonl.1",&[event(35,"review_done")]);
    r.log(&filename(30),&[event(30,"quote_pass")]);
    r.log("telemetry.jsonl",&[event(1,"search_call"),event(1,"search_call")]);
    r.log("telemetry.other.jsonl",&[event(31,"quote_reject")]);
    r.call(&["gate","pretool"],json!({"tool_name":"Bash","tool_input":{"command":"pwd"}}));
    let kb=r.0.join(".kb");
    assert!(kb.join(filename(1)).exists() && kb.join(filename(30)).exists());
    assert!(!kb.join("telemetry.jsonl.1").exists() && kb.join("telemetry.other.jsonl").exists());
    let got = r.review();
    assert_eq!(got["last_review"],event(35,"review_done")["ts"]);
    assert_eq!(got["coverage"]["complete"],true);
    assert_eq!(stats(&got),[2,0,0,0]);
    fs::remove_file(kb.join(filename(1))).unwrap();
    let lost=r.review();
    assert_eq!(lost["coverage"]["complete"],false);
    assert_eq!(lost["coverage"]["lost_through"],event(1,"test")["ts"]);
    assert_eq!(lost["last_review"],got["last_review"]);
}
#[test]
fn writers_and_snapshots_are_serialized_and_do_not_drop_same_second_events() {
    let r = &Sandbox::new();
    r.log("telemetry.jsonl",&[event(1,"search_call")]);
    thread::scope(|s| {
        for _ in 0..6 {
            s.spawn(|| for _ in 0..4 {
                r.call(&["gate","pretool"],json!({"tool_name":"Bash","tool_input":{"command":"pwd"}}));
            });
        }
        for _ in 0..4 { assert_eq!(stats(&r.review())[0],1); }
    });
    let x=r.review();
    assert_eq!(x["observability"]["gate_calls"],24);
    assert_eq!(x["coverage"]["malformed"],0);
    assert_eq!(stats(&x),[1,0,0,0]);
}

#[test]
fn antigravity_checkpoint_uses_child_id_current_path_and_real_invocation_fields() {
    let r=Sandbox::new();
    let invoke=|id:&str,n:u64,text:&str|r.call(&["gate","prompt"],json!({
        "hookEventName":"PreInvocation","workspacePaths":[&r.0],"conversationId":id,
        "rootConversationId":"same-parent","lastUserInput":text,"invocationNum":n,"initialNumSteps":20+n
    }));
    let write=|id:&str,path:&str,error:&str| {
        let mut msg=json!({"hookEventName":"PreToolUse","cwd":&r.0,"conversationId":id,
            "rootConversationId":"same-parent","toolCall":{"id":"write-id","name":"write_file","args":{"Path":r.0.join(path),"Content":"test"}}});
        r.call(&["gate","pretool"],msg.clone());
        fs::write(r.0.join(path),format!("---\nsituation: {id}\ntool: none\nverdict: fixture\n---\n")).unwrap();
        msg["hookEventName"]=json!("PostToolUse"); msg["error"]=json!(error);
        r.call(&["gate","posttool"],msg);
    };
    write("one",A,"");
    write("two",B,"");
    for i in 0..2 {
        let a=invoke("one",i,"continue");
        let b=invoke("two",i,"continue");
        assert!(a.contains("injectSteps") && a.contains(A) && !a.contains(B));
        assert!(b.contains(B) && !b.contains(A));
    }
    assert!(!invoke("same-parent",0,"continue").contains("self/records/"));
    assert!(invoke("two",5,&format!("@pin {A}")).contains(A));
    fs::write(r.0.join(A),"---\nsituation: external revision\ntool: none\n---\n").unwrap();
    assert!(!invoke("two",6,&format!("@pin {A}")).contains(A),"repeated input rebound a changed file");
    assert!(!invoke("one",3,"continue").contains(A));
    write("failed","self/records/failed.md","could not write");
    assert!(!invoke("failed",0,"continue").contains("failed.md"));
}

#[test]
fn no_samples_and_damaged_inventory_cannot_be_passed_off_as_success() {
    let r=Sandbox::new();
    assert!(r.call(&["review"],json!({})).contains("No event data"));
    r.log("telemetry.jsonl",&[event(6,"review_done")]);
    let expected=r.review()["last_review"].clone();
    let kb=r.0.join(".kb");
    assert!(kb.join("last-review.json").is_file());
    fs::write(kb.join("telemetry-state.json"),"{truncated").unwrap();
    r.log("telemetry.jsonl",&[event(8,"search_call"),event(7,"quote_pass")]);
    let got=r.review();
    assert_eq!(got["coverage"]["complete"],false);
    assert_eq!(stats(&got),[0,0,1,0]);
    assert_eq!(got["last_review"],expected);
    let current=kb.join("telemetry.jsonl");
    fs::OpenOptions::new().append(true).open(&current).unwrap().write_all(b"{partial").unwrap();
    r.call(&["gate","pretool"],json!({"tool_name":"Bash","tool_input":{"command":"pwd"}}));
    let check=r.review();
    assert_eq!(check["coverage"]["malformed"],1);
    assert_eq!(check["observability"]["gate_calls"],1);
    assert_eq!(check["last_review"],expected);
}

const EAST: &str = "self/records/2026-03-02-orchid-trail-east.md";
const WEST: &str = "self/records/2026-03-03-orchid-trail-west.md";
impl Sandbox {
    fn branch(&self, file:&str, by:&str, extra:&str) {
        let text=format!("---\nkind: note\ntool: none\nby: {by} · fixture\nsituation: branch in {file}\nverdict: test\n{extra}---\n");
        fs::write(self.0.join(file), text).unwrap();
    }
    fn ask(&self, id:&str, input:&str) -> String {
        self.event("UserPromptSubmit",id,json!({"prompt":input}))
    }
    fn agy(&self, id:&str, input:&str) -> String {
        self.call(&["gate","prompt"],json!({"hookEventName":"PreInvocation","lastUserInput":input,
            "conversationId":id,"rootConversationId":"same-root","workspacePaths":[&self.0]}))
    }
    fn accept(&self, ticket:&str, path:&str) -> bool {
        run_plug(&self.0,&["handoff",ticket,path],None,&[],&[]).status.success()
    }
}
fn receipt(text:&str) -> &str {
    text.split_once("plug handoff ").unwrap_or_else(||panic!("missing handoff hint: {text}")).1.split_whitespace().next().unwrap()
}

#[test]
fn privacy_controls_are_independent_and_do_not_rebind_another_window() {
    // A suspended window must neither inject a pending task nor use another
    // window's mode. A native client may repeat its input after every tool.
    let r=Sandbox::new();
    let sid="../private-id";
    r.write(sid,A,"private task");
    r.write("other",B,"other task");
    assert!(r.save(sid).contains("private task"));
    let redacted=|text:String| {
        for forbidden in ["private task","other task","private-id","private input",A,B,"Explicit handoff","topic_pulse"] {
            assert!(!text.contains(forbidden),"{text}");
        }
        text
    };
    assert!(redacted(r.ask(sid,"不用素体，private input")).contains("Base off"));
    assert!(r.save(sid).is_empty());
    assert!(redacted(r.resume(sid)).contains("Base off"));
    assert!(redacted(r.ask(sid,&format!("@pin {B}"))).contains("Base off"));
    let boot=r.call(&["status","--emit"],json!({"session_id":sid,"source":"resume","hook_event_name":"SessionStart"}));
    assert!(redacted(boot).contains("Base off"));
    assert!(r.save("other").contains("other task"));
    assert!(r.agy(sid,&format!("@pin {B}")).contains("Explicit handoff"));
    for _ in 0..2 {assert!(redacted(r.agy(sid,"/record off")).contains("Capture paused"));}
    assert!(redacted(r.agy(sid,"continue")).contains("Capture paused"));
    assert!(redacted(r.ask(sid,"不要记录")).contains("capture paused"));
    assert!(redacted(r.ask(sid,"恢复素体")).contains("Capture paused"));
    assert!(r.save(sid).is_empty());
    r.ask(sid,"恢复记录");
    assert!(r.save(sid).contains("private task"));
    assert!(redacted(r.agy(sid,"continue")).contains("Capture paused"));
    assert!(r.agy(sid,"/record on").contains(B));
    assert!(!r.0.join(".plug-off").exists());
    for entry in fs::read_dir(r.0.join(".kb/hooks/privacy")).unwrap().flatten() {
        assert!(!entry.file_name().to_string_lossy().contains("private-id"));
        if entry.file_name()!=".lock" {
            let flags:(bool,bool)=serde_json::from_slice(&fs::read(entry.path()).unwrap()).unwrap();
            assert_eq!(flags,(false,false));
        }
    }
}

#[test]
fn privacy_suppresses_prompts_cooldowns_handoff_and_record_side_effects() {
    // A stale ticket and a matching hint must not open side channels while
    // suspended. Resume requires the original conversation and correct client.
    let r=Sandbox::new();
    let yml=r.0.join("plug.yaml");
    let config=fs::read_to_string(&yml).unwrap();
    fs::write(yml,config+"\nprompt_hints:\n  - {id: 'orchid', pattern: 'private input', hint: 'synthetic private hint'}\n").unwrap();
    r.call(&["index"],json!({}));
    r.branch(EAST,"codex","");
    let takeover=r.ask("a","接手 Codex 的未确定路线");
    let ticket=receipt(&takeover);
    let no_id=r.call(&["gate","prompt"],json!({"turn_id":"a","prompt":"不用素体，private input"}));
    assert!(no_id.contains("Missing conversation ID") && !no_id.contains("synthetic private hint"));
    assert!(!r.0.join(".kb/hooks/privacy").exists());
    assert!(r.ask("a","/base off").contains("Base off"));
    assert!(!r.accept(ticket,EAST));
    let text="---\ntool: sunzi\nsituation: private input\nverdict: synthetic\ntopic: private input\n---\n";
    let data=json!({"tool_name":"Write","tool_input":{"file_path":A,"content":text}});
    r.event("PreToolUse","a",data.clone());
    fs::write(r.0.join(A),text).unwrap();
    assert!(r.event("PostToolUse","a",data).is_empty());
    assert!(!r.0.join(".kb/blind.jsonl").exists());
    let db=rusqlite::Connection::open(r.0.join(".kb/index.sqlite")).unwrap();
    assert_eq!(db.query_row("SELECT COUNT(*) FROM records WHERE file=?",[A],|row|row.get::<_,i64>(0)).unwrap(),0);
    assert_eq!(db.query_row("SELECT COUNT(*) FROM topic_pulse WHERE topic='private input'",[],|row|row.get::<_,i64>(0)).unwrap(),0);
    drop(db);
    assert!(r.call(&["gate","stop"],json!({"session_id":"a","hook_event_name":"Stop"})).is_empty());
    assert!(!r.0.join(".kb/hooks/stop").exists());
    assert!(!r.ask("a","private input").contains("synthetic private hint"));
    let mut other=json!({"turn_id":"two","prompt":"private input"});
    assert!(r.event("UserPromptSubmit","a",other.clone()).contains("synthetic private hint"));
    other["prompt"]=json!("/base off");
    assert!(r.event("UserPromptSubmit","a",other).contains("Base off"));
    let boot=r.call(&["status","--emit"],json!({"session_id":"a","transcript_path":"example/rollout-sample.jsonl"}));
    assert!(boot.contains("Base off"));
    r.ask("a","/base on");
    assert!(r.accept(ticket,EAST));
    assert!(r.event("PreCompact","a",json!({"turn_id":"next"})).is_empty());
}

#[test]
fn privacy_corruption_fails_closed_for_context_without_affecting_others() {
    let r=Sandbox::new();
    r.write("a",A,"private task");
    r.write("b",B,"other task");
    r.ask("a","/base off");
    let file=r.0.join(".kb/hooks/privacy").join(format!("claude-code.{}",hex::encode(Sha256::digest(b"a"))));
    fs::write(file,"{}").unwrap();
    assert!(r.save("a").is_empty());
    assert!(r.ask("a","continue").contains("Privacy state unavailable"));
    assert!(r.save("b").contains(B));
    let denied=r.event("PreToolUse","a",json!({"tool_name":"Bash","tool_input":{"command":"git push origin main"}}));
    assert!(denied.contains("deny"));
}

#[test]
fn privacy_stop_advances_the_importer_without_rebuilding_personal_material() {
    let r=Sandbox::new();
    let yml=r.0.join("plug.yaml");
    let config=fs::read_to_string(&yml).unwrap();
    fs::write(yml,config+"\nlogs: daily\n").unwrap();
    r.call(&["index"],json!({}));
    r.branch(EAST,"codex","");
    r.ask("a","不用素体");
    let stop=|sid:&str|run_plug(&r.0,&["gate","stop"],Some(&json!({"session_id":sid,"hook_event_name":"Stop"}).to_string()),
        &[("PLUG_TRACE_SOURCES","")],&[]);
    let off=stop("a");
    assert!(off.status.success() && off.stdout.is_empty());
    assert!(r.0.join(".kb/archive-v3.sqlite").is_file());
    let indexed=||rusqlite::Connection::open(r.0.join(".kb/index.sqlite")).unwrap()
        .query_row("SELECT COUNT(*) FROM records WHERE file=?",[EAST],|row|row.get::<_,i64>(0)).unwrap();
    assert_eq!(indexed(),0);
    assert!(stop("b").status.success());
    assert_eq!(indexed(),1);
}

#[test]
fn takeover_separates_the_named_author_from_the_receiving_client() {
    let r=Sandbox::new();
    r.branch(EAST,"codex","");
    r.branch(WEST,"Claude Code","");
    let ask=r.ask("same","请帮我接手 Codex 的 Orchid Trail 项目。");
    assert!(ask.contains(EAST) && !ask.contains(WEST),"{ask}");
    let msg=json!({"turn_id":"t","prompt":"接手 Claude Code 之前做的 Orchid Trail"});
    let answer=r.event("UserPromptSubmit","same",msg);
    assert!(answer.contains(WEST) && !answer.contains(EAST),"{answer}");
    assert!(r.save("same").contains(EAST));
    assert!(r.event("PreCompact","same",json!({"turn_id":"v"})).contains(WEST));
    assert!(r.resume("same").contains(EAST));
    assert!(r.event("SessionStart","same",json!({"turn_id":"w"})).contains(WEST));
    assert!(r.agy("same","接手 Codex 的 Orchid Trail").contains(EAST));
    assert!(!r.agy("sibling","continue").contains(EAST));
    r.branch(EAST,"codex","topic: changed\n");
    assert!(!r.agy("same","接手 Codex 的 Orchid Trail").contains(EAST));
    assert!(!r.resume("same").contains(EAST));
    assert!(r.event("SessionStart","same",json!({"turn_id":"x"})).contains(WEST));
}

#[test]
fn handoffs_respect_visible_replacements_and_explicit_retirement() {
    let r=Sandbox::new();
    let config=r.0.join("plug.yaml");
    let visible=fs::read_to_string(&config).unwrap();
    let prompt="接手 Codex 的 Orchid Trail";
    r.branch(EAST,"codex","");
    r.branch(WEST,"codex","supersedes: 2026-03-02-orchid-trail-east.md\n");
    r.call(&["index"],json!({}));
    assert!(r.ask("one",prompt).contains(WEST));
    fs::write(&config,format!("{visible}\nexclude: ['{WEST}']\n")).unwrap();
    for args in [vec!["index"],vec!["index","--full"]] {
        r.call(&args,json!({}));
        let answer=r.ask("two",prompt);
        assert!(answer.contains(EAST) && !answer.contains(WEST) && answer.contains("visible records"),"{answer}");
    }
    fs::write(&config,&visible).unwrap();
    assert!(!r.save("two").contains(EAST));
    assert!(r.ask("three",prompt).contains(WEST));
    fs::write(&config,format!("{visible}\nexclude: ['{WEST}']\n")).unwrap();
    r.branch(EAST,"codex","status: superseded\n");
    assert!(!r.ask("four",prompt).contains(EAST));
    r.call(&["index"],json!({}));
    assert!(!r.ask("five",&format!("@pin {EAST}")).contains("Explicit handoff"));
}

#[test]
fn natural_handoff_uses_live_active_records_and_strict_project_words() {
    let r=Sandbox::new();
    r.branch(EAST,"codex","");
    r.branch(WEST,"codex","supersedes: 2026-03-02-orchid-trail-east.md\n");
    r.branch(B,"antigravity","topic: 桂花地图\n");
    assert!(r.ask("a","take over Orchid Trail").contains(WEST));
    assert!(r.ask("b","接手 Antigravity 的桂花地图项目").contains(B));
    r.branch("self/records/2026-09-01-orchid-trailers.md","codex","");
    assert!(r.ask("c","接手 Codex 的 Orchid Trail").contains(WEST));
    r.write("a",A,"extra notes");
    assert!(r.save("a").contains(WEST));
    assert!(r.ask("a","@pin clear").contains("cleared"));
    assert!(!r.save("a").contains(WEST));
    r.branch("self/records/2026-03-01-claude-workshop.md","codex","");
    assert!(r.ask("d","接手 Claude Workshop").contains("claude-workshop"));
    assert!(!r.ask("e","接手 Claude Code 的 Orchid Trail").contains("Explicit handoff"));
}

#[test]
fn ambiguous_takeovers_require_a_valid_single_use_reply_and_never_reuse_an_old_pin() {
    let r=Sandbox::new();
    r.write("target",A,"existing task");
    r.branch(EAST,"codex","");
    r.branch(WEST,"codex","");
    let prompt="接手 Codex 的 Orchid Trail";
    let hint=r.ask("target",prompt);
    let token=receipt(&hint);
    assert!(hint.contains("ask one short question") && !hint.contains("Explicit handoff"));
    assert!(!r.save("target").contains("self/records/"));
    assert!(!r.accept(token,"self/RULES.md"));
    assert!(!r.accept(token,"../../missing.md"));
    assert!(!r.accept(&token.replace("claude-code","codex"),EAST));
    assert!(!r.accept("claude-code.../../wrong",EAST));
    let other=r.ask("other","接手 Codex 的 Orchid Trail");
    assert_ne!(token,receipt(&other));
    assert!(r.accept(token,WEST));
    assert!(!r.accept(token,EAST));
    assert!(r.save("target").contains(WEST));
    assert!(!r.save("other").contains(WEST));
    assert!(r.accept(receipt(&other),EAST));
    assert!(r.save("other").contains(EAST));
    let old=r.ask("target",prompt);
    let next=r.ask("target",prompt);
    assert_ne!(receipt(&old),receipt(&next));
    assert!(!r.accept(receipt(&old),WEST));
    r.ask("target","取消接手");
    assert!(!r.accept(receipt(&next),WEST));
    let agy=r.agy("one",prompt);
    assert_eq!(receipt(&agy),receipt(&r.agy("one",prompt)));
    assert!(r.accept(receipt(&agy),EAST));
    assert!(r.agy("one",prompt).contains(EAST));
    assert!(!r.agy("two",prompt).contains("Explicit handoff"));
}

#[test]
fn ordinary_input_off_mode_and_unstable_ids_do_not_start_a_takeover() {
    let r=Sandbox::new();
    r.branch(EAST,"codex","");
    r.write("active",A,"keep me");
    for text in ["我可以直接让它接手吗","请不要接手 Orchid Trail","接手 Orchid Trail 吗？","接手会怎样呢","解释一下接手这个词","How do I take over Orchid Trail?"] {
        let msg=r.ask("active",text);
        assert!(!msg.contains("handoff"),"{text}: {msg}");
        assert!(r.save("active").contains(A));
    }
    let call=json!({"hook_event_name":"UserPromptSubmit","cwd":&r.0,"turn_id":"unstable","prompt":"接手 Orchid Trail"});
    assert!(!r.call(&["gate","prompt"],call).contains("handoff"));
    let hint=r.ask("active","接手上次讨论过的那份景点路线");
    assert!(!hint.contains("上次讨论"));
    for row in fs::read_dir(r.0.join(".kb/pins/claude-code")).unwrap().flatten() {
        if row.path().extension().is_some_and(|e|e=="json") {
            assert!(!fs::read_to_string(row.path()).unwrap().contains("上次讨论"));
        }
    }
    fs::write(r.0.join(".plug-off"),"").unwrap();
    assert!(!r.accept(receipt(&hint),EAST));
    assert!(r.ask("off","接手 Orchid Trail").is_empty());
    assert_eq!(r.agy("off","接手 Orchid Trail").trim(),"{}");
}

#[test]
fn a_resolution_checks_author_candidates_revision_and_active_head_again() {
    let r=Sandbox::new();
    r.branch(EAST,"codex","");
    r.branch(WEST,"codex","");
    r.branch(A,"claude-code","");
    r.branch(B,"codex","");
    let ask=r.ask("one","接手 Codex 的 Orchid Trail");
    assert!(ask.contains(EAST) && ask.contains(WEST));
    let ticket=receipt(&ask);
    assert!(!r.accept(ticket,A),"wrong author");
    assert!(!r.accept(ticket,B),"unrelated active record");
    r.branch(WEST,"codex","topic: edited\n");
    assert!(!r.accept(ticket,WEST),"did not verify the version shown");
    r.branch(A,"codex","supersedes: 2026-03-02-orchid-trail-east.md\n");
    assert!(!r.accept(ticket,EAST),"already superseded");
    assert!(!r.save("one").contains("self/records/"));
    let informal=r.ask("two","接手 Codex 的那个散步路线策划");
    r.branch(B,"antigravity","");
    assert!(!r.accept(receipt(&informal),B));
    assert!(!r.accept(receipt(&informal),EAST));
    assert!(r.accept(receipt(&informal),WEST));
    assert!(r.save("two").contains(WEST));
}

#[test]
fn a_new_process_accepts_intact_rollover_and_still_detects_loss() {
    // Simulate a crash between rename + append and manifest publication. An external
    // rotator can also leave the replacement LIVE exactly as long as the old one.
    for (same_size, append_first) in [(false, false), (false, true), (true, false), (true, true)] {
        let r = Sandbox::new();
        let kb = r.0.join(".kb");
        r.log("telemetry.jsonl", &[event(8,"quote_pass"), event(0,"quote_pass")]);
        assert_eq!(r.review()["coverage"]["complete"], true);
        fs::rename(kb.join("telemetry.jsonl"), kb.join("telemetry.jsonl.1")).unwrap();
        let replacement = [event(0,"quote_pass"), event(0,"quote_pass")];
        r.log("telemetry.jsonl", &replacement[..if same_size {2} else {1}]);
        if append_first {
            r.call(&["gate","pretool"],json!({"tool_name":"Bash","tool_input":{"command":"pwd"}}));
        }
        for _ in 0..2 {
            let after = r.review();
            assert_eq!(after["coverage"]["complete"], true, "{after}");
            assert_eq!(stats(&after)[2], if same_size {3} else {2});
        }
        fs::remove_file(kb.join("telemetry.jsonl.1")).unwrap();
        let lost = r.review();
        assert_eq!(lost["coverage"]["complete"], false);
        assert_eq!(lost["coverage"]["lost_through"], event(0,"quote_pass")["ts"]);
    }
}

#[test]
fn nested_posttool_and_prompt_cooldowns_treat_topics_as_data() {
    let r = Sandbox::new();
    let path = r.0.join("plug.yaml");
    let mut config = fs::read_to_string(&path).unwrap();
    config.push_str("\nprompt_hints:\n  - {id: 'hi/../../other', pattern: 'ci/cd', hint: 'synthetic hint'}\n");
    fs::write(path, config).unwrap();
    r.call(&["index"],json!({}));
    let topic = "ci/cd/../../../../sentinel";
    let sentinel = r.0.join("sentinel");
    fs::write(&sentinel, "unchanged").unwrap();
    let mut edit = json!({"hook_event_name":"PreToolUse","session_id":"nested",
        "cwd":r.0.join("self"), "tool_name":"Write","tool_input":{"file_path":"records/window-a.md"}});
    assert!(r.call(&["gate","pretool"], edit.clone()).is_empty());
    fs::write(r.0.join(A), format!("---\nkind: note\ntool: none\ntopic: {topic}\nsituation: sample\nverdict: test\n---\n")).unwrap();
    edit["hook_event_name"]=json!("PostToolUse");
    r.call(&["gate","posttool"], edit);
    assert!(r.save("nested").contains(A));
    let prompt = json!({"prompt":topic});
    assert!(r.event("UserPromptSubmit","nested",prompt.clone()).contains("synthetic hint"));
    assert!(!r.event("UserPromptSubmit","nested",prompt).contains("synthetic hint"));
    assert_eq!(fs::read_to_string(sentinel).unwrap(), "unchanged");
    for (kind,key) in [("hint","hi/../../other"),("pulse",topic)] {
        let hash = hex::encode(Sha256::digest(key.as_bytes()));
        assert!(r.0.join(format!(".kb/hooks/{kind}_{}", &hash[..16])).is_file());
    }
    let db=rusqlite::Connection::open(r.0.join(".kb/index.sqlite")).unwrap();
    let pulse: (u64,u64) = db.query_row("SELECT sessions_since,fragments_since FROM topic_pulse WHERE topic=?",[topic],
        |row|Ok((row.get(0)?,row.get(1)?))).unwrap();
    assert_eq!(pulse,(1,1));
}

#[test]
fn simultaneous_posttools_wait_for_an_index_writer_and_keep_independent_blind_rows() {
    // A competing index transaction can outlive SQLite's ordinary one-second wait.
    // Every hook process must still publish its own record and a complete JSON line.
    let r = &Sandbox::new();
    r.call(&["index"], json!({}));
    let db = rusqlite::Connection::open(r.0.join(".kb/index.sqlite")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    let start = &std::sync::Barrier::new(6);
    thread::scope(|scope| {
        for i in 0..5 {
            scope.spawn(move || {
                let rel = format!("self/records/held-{i}.md");
                let record = format!("---\ntool: sunzi\ntopic: held\nsituation: sample\nverdict: concurrent{i}\n---\n## Basis\nconcurrent{i}\n");
                fs::write(r.0.join(&rel),record).unwrap();
                start.wait();
                let response = r.event("PostToolUse",&format!("held-{i}"),
                    json!({"tool_name":"Write","tool_input":{"file_path":rel}}));
                assert!(!response.contains("update failed"), "{response}");
            });
        }
        start.wait();
        thread::sleep(std::time::Duration::from_millis(1500));
        db.execute_batch("COMMIT").unwrap();
    });
    let blind = fs::read_to_string(r.0.join(".kb/blind.jsonl")).unwrap();
    let entries: Vec<Value> = blind.lines().map(|s|serde_json::from_str(s).unwrap()).collect();
    for i in 0..5 {
        let file = format!("self/records/held-{i}.md");
        let query = format!("concurrent{i}");
        assert_eq!(entries.iter().filter(|v|v["file"]==file).count(),1);
        assert!(r.call(&["search",&query,"--no-stale"],json!({})).contains(&file));
    }
    let pulse: i64 = db.query_row("SELECT fragments_since FROM topic_pulse WHERE topic='held'",[],|row|row.get(0)).unwrap();
    assert_eq!(pulse,5);
}

#[test]
fn failed_posttool_surfaces_a_fixed_advisory_and_off_mode_leaves_no_commitment() {
    let r = Sandbox::new();
    let file=r.0.join(A);
    fs::write(&file,"---\ntool: sunzi\nsituation: diagnostic\nverdict: synthetic\n---\n").unwrap();
    fs::write(r.0.join(".kb/index.sqlite"),"invalid SQLite").unwrap();
    let post=json!({"tool_name":"Write","tool_input":{"file_path":A}});
    fs::write(r.0.join(".plug-off"),"").unwrap();
    r.event("PostToolUse","held",post.clone());
    assert!(!r.0.join(".kb/blind.jsonl").exists());
    fs::remove_file(r.0.join(".plug-off")).unwrap();
    let report=r.event("PostToolUse","held",post);
    assert!(report.contains("local index update failed") && !report.contains(A),"{report}");
}

#[test]
fn handoffs_recheck_replacements_before_and_after_indexing() {
    let r=Sandbox::new();
    r.branch(EAST,"Claude Code","topic: 蓝桥\n");
    r.call(&["index"],json!({}));
    for id in ["live","indexed","stale"] {
        assert!(r.agy(id,"接手蓝桥").contains(EAST));
    }
    assert!(r.ask("compact","接手蓝桥").contains(EAST));
    assert!(r.save("compact").contains(EAST));
    r.branch(WEST,"codex","topic: 蓝桥\nsupersedes: [records/2026-03-02-orchid-trail-east.md]\n");
    let check=|s:String|{
        assert!(s.contains("superseded") && !s.contains(EAST) && !s.contains(WEST),"{s}");
    };
    check(r.agy("live","继续"));
    check(r.resume("compact"));
    assert!(!r.agy("wrong","接手 Claude Code 的蓝桥").contains(EAST));
    assert!(r.ask("right","接手蓝桥").contains(WEST));
    r.call(&["index"],json!({}));
    check(r.agy("indexed","继续"));
    check(r.ask("manual",&format!("@pin {EAST}")));
    fs::remove_file(r.0.join(WEST)).unwrap();
    check(r.agy("stale","继续"));
    assert!(!r.agy("live","继续").contains(EAST));
}

#[test]
fn unrelated_paths_and_extensions_do_not_retire_a_handoff() {
    let r=Sandbox::new();
    r.branch(EAST,"Claude Code","topic: 蓝桥\n");
    r.branch(WEST,"codex","supersedes: [elsewhere/2026-03-02-orchid-trail-east.md]\nextends: 2026-03-02-orchid-trail-east.md\n");
    assert!(r.ask("live","接手蓝桥").contains(EAST));
    r.call(&["index"],json!({}));
    assert!(r.agy("indexed","接手蓝桥").contains(EAST));
}
