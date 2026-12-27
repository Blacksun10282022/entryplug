//! The working project can differ from the hook's current directory or startup arguments.
use serde_json::{json,Value};
use std::{fs,io::Write,path::PathBuf,process::{Command,Stdio},time::SystemTime};

struct Fixture(PathBuf);
impl Drop for Fixture {fn drop(&mut self) {let _=fs::remove_dir_all(&self.0);}}
impl Fixture {
    fn new() -> Self {
        let nonce=SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos();
        let dir=std::env::temp_dir().join(format!("plug-event-{}-{nonce}",std::process::id()));
        fs::create_dir(&dir).unwrap();
        for project in ["sample 库","sample 库/nested","other"] {
            let root=dir.join(project);
            fs::create_dir_all(root.join("work")).unwrap();
            fs::write(root.join("plug.yaml"),format!("shape_version: 2\nprompt_hints: [{{id: tag, pattern: ping, hint: '{project} hint', cooldown_hours: 0}}]\n")).unwrap();
        }
        Self(dir)
    }
    fn call(&self,args:&[&str],event:Value,vars:&[(&str,&str)])->String {
        self.raw(args,&event.to_string(),vars)
    }
    fn raw(&self,args:&[&str],event:&str,vars:&[(&str,&str)])->String {
        let mut child=Command::new(env!("CARGO_BIN_EXE_plug")).args(args).current_dir(&self.0)
            .env_remove("PLUG_ROOT").env_remove("CODEX_THREAD_ID").env_remove("ENTRYPLUG_BLIND_TICKET").env_remove("KB_APPROVE")
            .env("HOME",&self.0).env("USERPROFILE",&self.0).env("CODEX_HOME",&self.0)
            .envs(vars.iter().copied()).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(event.as_bytes()).unwrap();
        let out=child.wait_with_output().unwrap();
        assert!(out.status.success() || args.contains(&"--json"));
        String::from_utf8(out.stdout).unwrap().trim().into()
    }
}

#[test]
fn boot_matches_the_project_in_the_event_and_manual_status_stays_explicit() {
    let f=Fixture::new();
    let project=f.0.join("sample 库");
    for client in ["claude","codex","antigravity"] {
        let mut args=vec!["--root",project.to_str().unwrap(),"status","--emit"];
        if client=="antigravity" {args.push(client);}
        let boot=|dir:&str| {
            let cwd=f.0.join(dir);
            let event=match client {
                "antigravity"=>json!({"hookEventName":"SessionStart","workspacePaths":[cwd],"conversationId":"abc"}),
                "codex"=>json!({"hook_event_name":"SessionStart","cwd":cwd,"session_id":"abc","transcript_path":"rollout-sample.jsonl"}),
                _=>json!({"hook_event_name":"SessionStart","cwd":cwd,"session_id":"abc"}),
            };
            f.call(&args,event,&[])
        };
        assert!(boot("sample 库/work").contains("entry plug boot"));
        for outside in [".","other","sample 库/nested"] {
            assert_eq!(boot(outside),if client=="antigravity" {"{}"} else {""},"{client} in {outside}");
        }
    }
    assert!(f.call(&["--root",project.to_str().unwrap(),"status","--json"],json!({"cwd":f.0}),&[]).contains("layers"));
}

#[test]
fn a_missing_or_incomplete_hook_payload_cannot_publish_another_project() {
    let f=Fixture::new();
    let path=f.0.join("sample 库");
    let root=path.to_str().unwrap();
    let encoded=hex::encode(root.as_bytes());
    for raw in ["","null","{","{}","[]"] {
        for client in ["claude-code","codex","antigravity"] {
            let text=f.raw(&["--root",root,"status","--emit",client],raw,&[]);
            assert!(text.is_empty() || text=="{}","unexpected startup from {client}");
        }
        assert!(f.raw(&["--root-hex",&encoded,"status","--emit"],raw,&[]).is_empty());
    }
}

#[test]
fn resume_without_a_rollout_path_uses_only_a_matching_codex_thread() {
    let f=Fixture::new();
    let root=f.0.join("sample 库");
    let boot=["--root",root.to_str().unwrap(),"status","--emit"];
    let prompt=json!({"cwd":root,"turn_id":"first","session_id":"same","prompt":"/base off"});
    assert!(f.call(&["gate","prompt"],prompt,&[]).contains("Base off"));
    let event=json!({"hook_event_name":"SessionStart","cwd":root,"session_id":"same","transcript_path":null});
    for thread in ["other","same"] {
        let answer=f.call(&boot,event.clone(),&[("CODEX_THREAD_ID",thread)]);
        assert_eq!(answer.contains("Base off"),thread=="same");
        assert_eq!(answer.contains("entry plug boot"),thread!="same");
    }
    let missing=json!({"cwd":root,"prompt":"ping"});
    assert!(f.call(&["gate","prompt"],missing,&[("CODEX_THREAD_ID","same")]).contains("sample 库 hint"));
}

#[test]
fn inherited_cli_root_cannot_reroute_a_host_prompt() {
    let f=Fixture::new();
    let root=f.0.join("sample 库");
    let prompt=|dir:&str,text:&str|f.call(&["gate","prompt"],json!({
        "hook_event_name":"UserPromptSubmit","cwd":f.0.join(dir),"session_id":"abc","prompt":text
    }),&[("PLUG_ROOT",root.to_str().unwrap())]);
    assert_eq!(prompt(".","/base off"),"");
    assert!(!root.join(".kb/hooks/privacy").exists());
    assert!(prompt("other","ping").contains("other hint"));
    assert!(prompt("sample 库/work","ping").contains("sample 库 hint"));
}

#[test]
fn cross_project_tools_keep_both_protections_and_only_the_active_telemetry() {
    let f=Fixture::new();
    let root=f.0.join("sample 库");
    let other=f.0.join("other");
    fs::write(root.join("plug.yaml"),"outbound: [{tool: Bash, match: '^send-draft$'}]\n").unwrap();
    let check=|cwd:&PathBuf,tool:&str,input:Value|f.call(&["gate","pretool"],json!({
        "cwd":cwd,"tool_name":tool,"tool_input":input,"session_id":"abc"
    }),&[("PLUG_ROOT",root.to_str().unwrap())]);
    for cwd in [&f.0,&other] {
        let edit=json!({"file_path":root.join("self/RULES.md")});
        assert!(check(cwd,"Write",edit).contains("berserk lock"));
        assert!(check(cwd,"Bash",json!({"command":"send-draft"})).contains("sortie lock"));
        assert_eq!(check(cwd,"Bash",json!({"command":"pwd"})),"");
    }
    assert!(check(&other,"Write",json!({"file_path":"plug.yaml"})).contains("berserk lock"));
    assert!(!root.join(".kb").exists());
    assert!(other.join(".kb/hooks/outbound").is_file());
}
