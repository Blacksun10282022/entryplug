//! Health reports must distinguish missing evidence from a measured success.
use rusqlite::Connection;
use serde_json::{json,Value};
use std::{fs,path::PathBuf,process::{Command,Output},sync::atomic::{AtomicUsize,Ordering}};

struct Repo(PathBuf);
impl Drop for Repo {
    fn drop(&mut self) {let _=fs::remove_dir_all(&self.0);}
}
impl Repo {
    fn new()->Self {
        static NEXT:AtomicUsize=AtomicUsize::new(0);
        let root=std::env::temp_dir().join(format!("ep-evidence-{}-{}-{}",std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap(),NEXT.fetch_add(1,Ordering::Relaxed)));
        fs::create_dir_all(root.join(".kb/hooks")).unwrap();
        fs::create_dir_all(root.join("self")).unwrap();
        let r=Self(root);
        r.write("plug.yaml","shape_version: 2\n");
        r
    }
    fn write(&self,key:&str,value:&str){fs::write(self.0.join(key),value).unwrap();}
    fn run(&self,args:&[&str])->Output {
        let mut c=Command::new(env!("CARGO_BIN_EXE_plug"));
        c.current_dir(&self.0).arg("--root").arg(&self.0).args(args)
            .env("HOME",&self.0).env("USERPROFILE",&self.0).env("GIT_CEILING_DIRECTORIES",self.0.parent().unwrap())
            .env("CODEX_HOME",self.0.join(".codex")).env("CLAUDE_CONFIG_DIR",self.0.join(".claude"))
            .env_remove("GIT_DIR").env_remove("GIT_WORK_TREE")
            .env_remove("PLUG_ROOT").env_remove("ENTRYPLUG_BLIND_TICKET");
        // A contact probe in this test must never launch an installed client.
        if args.contains(&"--contact"){c.env("PATH",&self.0);}
        c.output().unwrap()
    }
    fn report(&self,command:&str,list:&str,key:&str,expected:&str)->Value {
        let o=self.run(&[command,"--json"]);
        let v:Value=serde_json::from_slice(&o.stdout).unwrap();
        v[list].as_array().unwrap().iter().find(|p|p[key]==expected).unwrap().clone()
    }
    fn layer(&self,key:&str)->Value {self.report("status","layers","key",key)}
}

#[test]
fn a_standalone_health_file_cannot_certify_an_archive() {
    let r=Repo::new();
    let db=Connection::open(r.0.join(".kb/archive-v3.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE messages(pilot TEXT); INSERT INTO messages VALUES('codex');").unwrap();
    let row=json!({"name":"codex","verified":true,"messages":1,"checked_messages":1,"sources":1,
        "gaps":0,"checked_at":chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()});
    r.write(".kb/trace-health.json",&json!({"pilots":[row]}).to_string());
    let pilot=||r.report("doctor","pilots","name","codex");
    let missing=pilot();
    assert_eq!(missing["status"],"unknown");
    assert_eq!(missing["source_verified"],false);
    db.execute_batch("CREATE TABLE trace_checks(pilot TEXT PRIMARY KEY, report TEXT)").unwrap();
    assert_eq!(pilot()["status"],"failed");
    db.execute("INSERT INTO trace_checks VALUES('codex',?)",[row.to_string()]).unwrap();
    let verified=pilot();
    assert_eq!(verified["status"],"verified");
    assert_eq!(verified["source_verified"],true);
}

#[test]
fn check_and_doctor_require_recent_well_formed_hook_times() {
    let r=Repo::new();
    let stamp=|s:&str|for name in ["precommit","precompact","outbound","stop"]{
        r.write(&format!(".kb/hooks/{name}"),s);
    };
    let warnings=||String::from_utf8(r.run(&["check","--no-numbers","--no-expire"]).stdout).unwrap()
        .matches("WARNING hook ").count();
    let activity=||r.report("doctor","checks","id","hook_evidence");
    let now=chrono::Local::now();
    for invalid in [(now+chrono::Duration::days(1)).format("%Y-%m-%dT%H:%M:%S").to_string(),
        now.format("%Y-%m-%d-bad").to_string()]{
        stamp(&invalid);
        assert_eq!(warnings(),4);
        assert_eq!(activity()["status"],"unknown");
    }
    stamp(&now.format("%Y-%m-%dT%H:%M:%S").to_string());
    assert_eq!(warnings(),0);
    assert_eq!(activity()["status"],"verified");
}

#[test]
fn absent_git_is_optional_but_a_broken_worktree_is_not_clean() {
    let r=Repo::new();
    assert_eq!(r.layer("worktree")["ok"],true);
    r.write(".git","gitdir: ./missing-metadata\n");
    let broken=r.layer("worktree");
    assert_eq!(broken["ok"],false);
    assert!(broken["detail"].as_str().unwrap().contains("unavailable"));
}

#[test]
fn two_missing_manuals_cannot_count_as_a_visible_mirror() {
    let r=Repo::new();
    r.write("plug.yaml","shape_version: 2\ntools:\n  - {name: birch, path: tools/birch}\n");
    fs::create_dir_all(r.0.join("tools/birch")).unwrap();
    let contact=||String::from_utf8(r.run(&["check","--contact","codex"]).stdout).unwrap();
    let check=||r.run(&["check","--no-numbers","--no-expire"]);
    assert!(contact().contains("manual visible FAIL"));
    assert_eq!(r.layer("equipment")["ok"],false);
    assert!(String::from_utf8(check().stdout).unwrap().contains("SKILL.md"));
    let manual="---\nname: birch\ndescription: Review draft releases\n---\n";
    r.write("tools/birch/SKILL.md",manual);
    assert_eq!(r.layer("equipment")["ok"],true);
    assert!(contact().contains("manual visible FAIL"));
    fs::create_dir_all(r.0.join(".agents/skills/birch")).unwrap();
    r.write(".agents/skills/birch/SKILL.md",manual);
    assert!(contact().contains("manual visible OK"));
}
