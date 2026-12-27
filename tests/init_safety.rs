//! Installation tests use private, locally generated Git repositories. Neither
//! global settings nor client configuration from the host may enter a test.
mod support;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path,PathBuf};
use std::process::{Command,Output};
use std::sync::atomic::{AtomicUsize,Ordering};

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {let _=fs::remove_dir_all(&self.0);}
}
fn put(path:&Path,content:&str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path,content).unwrap();
}
fn snapshot(dir:&Path)->BTreeMap<PathBuf,(u32,Vec<u8>)> {
    let mut files=BTreeMap::new();
    for child in fs::read_dir(dir).unwrap() {
        let path=child.unwrap().path();
        let m=path.symlink_metadata().unwrap();
        #[cfg(unix)]
        let mode={use std::os::unix::fs::PermissionsExt; m.permissions().mode()};
        #[cfg(windows)]
        let mode={use std::os::windows::fs::MetadataExt; m.file_attributes()};
        if m.is_file() {
            files.insert(path.clone(),(mode,fs::read(path).unwrap()));
        } else {
            if m.is_dir() && fs::read_link(&path).is_err() {files.extend(snapshot(&path));}
            files.insert(path,(mode,Vec::new()));
        }
    }
    files
}
impl Fixture {
    fn new()->Self {
        static NEXT:AtomicUsize=AtomicUsize::new(0);
        let dir=support::temp_dir().join(format!("ep-init-{}-{}-{}",std::process::id(),chrono::Utc::now().timestamp_nanos_opt().unwrap(),NEXT.fetch_add(1,Ordering::Relaxed)));
        fs::create_dir(&dir).unwrap();
        let f=Self(dir);
        fs::create_dir(f.0.join("home")).unwrap();
        f
    }
    fn command(&self,root:&Path,exe:&str)->Command {
        let mut command=Command::new(exe);
        command.current_dir(root).env_remove("PLUG_ROOT").env_remove("PLUG_BIN")
            .env("HOME",self.0.join("home")).env("USERPROFILE",self.0.join("home"))
            .env("GIT_CONFIG_NOSYSTEM","1").env("GIT_CONFIG_GLOBAL",self.0.join("global"))
            .env("GIT_TERMINAL_PROMPT","0").env("GIT_CEILING_DIRECTORIES",&self.0);
        for k in ["GIT_DIR","GIT_WORK_TREE","GIT_COMMON_DIR","GIT_INDEX_FILE","GIT_CONFIG_COUNT","GIT_CONFIG_PARAMETERS"] {command.env_remove(k);}
        command
    }
    fn git(&self,repo:&Path,args:&[&str])->Output {
        self.command(repo,"git").args(args).output().unwrap()
    }
    fn pass(&self,repo:&Path,args:&[&str]) {
        let out=self.git(repo,args);
        assert!(out.status.success(),"{args:?}: {}",String::from_utf8_lossy(&out.stderr));
    }
    fn plug(&self,repo:&Path,args:&[&str])->Output {
        self.command(repo,env!("CARGO_BIN_EXE_plug")).args(args).output().unwrap()
    }
    fn project(&self,name:&str)->PathBuf {
        let repo=self.0.join(name);
        put(&repo.join("plug.yaml"),"shape_version: 2\n");
        self.pass(&repo,&["init","-q"]);
        repo
    }
    fn reject(&self,repo:&Path,reason:&str) {
        let before=snapshot(&self.0);
        let out=self.plug(repo,&["init","--pilot","all"]);
        let text=String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && text.contains(reason),"expected {reason}, got {text}");
        assert_eq!(before,snapshot(&self.0),"an invalid install wrote files");
    }
    fn preview(&self,repo:&Path,expected:&str) {
        let before=snapshot(&self.0);
        let out=self.plug(repo,&["init","--pilot","all","--print"]);
        let text=String::from_utf8_lossy(&out.stdout).replace('\\',"/");
        assert!(out.status.success() && text.contains(expected),"{text}");
        assert_eq!(before,snapshot(&self.0),"preview wrote files");
    }
}
fn original_hook(path:&Path) {
    put(path,"#!/bin/sh\necho original-local-check >&2\nexit 42\n");
    #[cfg(unix)]
    {use std::os::unix::fs::PermissionsExt; fs::set_permissions(path,fs::Permissions::from_mode(0o755)).unwrap();}
}
// Exercise the generated argv from a different directory, as the contact probe
// invokes the current executable directly and cannot expose a broken hook command.
#[test]
fn codex_boot_preserves_unicode_and_repeated_spaces_and_upgrades_in_place() {
    let f=Fixture::new();
    let repo=f.project("工作  目录");
    let bin="本机/plug.exe";
    let run=|args:&[&str]|f.command(&repo,env!("CARGO_BIN_EXE_plug")).env("PLUG_BIN",bin).args(args).output().unwrap();
    let hooks=repo.join(".codex/hooks.json");
    put(&hooks,r#"{"hooks":{"SessionStart":[{"hooks":[{"command":"old/plug.exe --root old path status --emit"}]}]}}"#);
    let before=snapshot(&f.0);
    let preview=run(&["init","--pilot","codex","--print"]);
    assert!(preview.status.success() && String::from_utf8_lossy(&preview.stdout).contains("encoded workspace"));
    assert_eq!(before,snapshot(&f.0));
    for _ in 0..2 {assert!(run(&["init","--pilot","codex"]).status.success());}
    let data:serde_json::Value=serde_json::from_slice(&fs::read(hooks).unwrap()).unwrap();
    let starts=data["hooks"]["SessionStart"].as_array().unwrap();
    assert_eq!(starts.len(),2);
    let words:Vec<_>=starts[0]["hooks"][0]["command"].as_str().unwrap().split_whitespace().collect();
    assert_eq!(words[0],bin);
    let mut launch=f.command(&f.0,env!("CARGO_BIN_EXE_plug"));
    launch.env("CODEX_HOME",f.0.join("home")).args(&words[1..]);
    // The hook process starts outside the workspace. An empty event must
    // reveal nothing. The host must identify the project in its actual input.
    let missing=launch.output().unwrap();
    assert!(missing.status.success() && missing.stdout.is_empty());
    let mut child=launch.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    let event=serde_json::json!({"hook_event_name":"SessionStart","session_id":"sample",
        "transcript_path":"rollout-sample.jsonl","cwd":repo});
    serde_json::to_writer(child.stdin.take().unwrap(),&event).unwrap();
    let result=child.wait_with_output().unwrap();
    assert!(result.status.success(),"{}",String::from_utf8_lossy(&result.stderr));
    assert!(String::from_utf8_lossy(&result.stdout).contains("SessionStart"));
    let mcp=fs::read_to_string(repo.join(".codex/config.toml")).unwrap().parse::<toml::Value>().unwrap();
    assert!(mcp["mcp_servers"]["entryplug"]["args"][1].as_str().unwrap().ends_with("工作  目录"));
}
#[test]
fn codex_cannot_publish_or_certify_an_executable_split_across_words() {
    let f=Fixture::new();
    let repo=f.project("local");
    put(&repo.join("plug.yaml"),"shape_version: 2\noutbound: [{tool: Bash}]\n");
    original_hook(&repo.join(".git/hooks/pre-commit"));
    let bin="local tools/plug.exe";
    let run=|args:&[&str]|f.command(&repo,env!("CARGO_BIN_EXE_plug")).env("PLUG_BIN",bin)
        .env("CODEX_HOME",f.0.join("home")).args(args).output().unwrap();
    let before=snapshot(&f.0);
    let preview=run(&["init","--pilot","all","--dry-run"]);
    assert!(preview.status.success() && String::from_utf8_lossy(&preview.stdout).contains("Installation blocked"));
    let install=run(&["init","--pilot","all","--link-skills"]);
    assert!(!install.status.success() && String::from_utf8_lossy(&install.stderr).contains("executable path without spaces"));
    assert_eq!(before,snapshot(&f.0));
    // Old versions wrote a valid-looking handler even when it could not launch.
    assert!(f.command(&repo,env!("CARGO_BIN_EXE_plug")).env("PLUG_BIN","local/plug.exe").args(["init","--pilot","codex"]).output().unwrap().status.success());
    for rel in [".codex/hooks.json",".codex/config.toml"] {
        let file=repo.join(rel);
        put(&file,&fs::read_to_string(&file).unwrap().replace("local/plug.exe",bin));
    }
    let status=run(&["status","--json"]);
    assert!(String::from_utf8_lossy(&status.stdout).contains("executable path without spaces"),"{}",String::from_utf8_lossy(&status.stdout));
    let report:serde_json::Value=serde_json::from_slice(&run(&["doctor","--json"]).stdout).unwrap();
    assert_eq!(report["pilots"].as_array().unwrap().iter().find(|p|p["name"]=="codex").unwrap()["config_ok"],false);
}
#[test]
fn shell_hooks_accept_a_spaced_executable_and_workspace() {
    let f=Fixture::new();
    let repo=f.project("工作  目录");
    let bin=f.0.join("local tools").join(if cfg!(windows) {"plug.exe"} else {"plug"});
    fs::create_dir_all(bin.parent().unwrap()).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_plug"),&bin).unwrap();
    let exe=bin.to_str().unwrap().replace('\\',"/");
    for pilot in ["claude-code","antigravity"] {
        let o=f.command(&repo,env!("CARGO_BIN_EXE_plug")).env("PLUG_BIN",&exe).args(["init","--pilot",pilot]).output().unwrap();
        assert!(o.status.success(),"{}",String::from_utf8_lossy(&o.stderr));
    }
    let agy=repo.join(".agents/plugins/entryplug");
    let hooks:serde_json::Value=serde_json::from_slice(&fs::read(agy.join("hooks.json")).unwrap()).unwrap();
    assert_eq!(hooks["sortie-lock"]["PreToolUse"][0]["hooks"][0]["command"],format!("\"{exe}\" gate pretool"));
    let boot=hooks["boot-panel"]["SessionStart"][0]["command"].as_str().unwrap();
    #[cfg(windows)]
    let run={use std::os::windows::process::CommandExt; f.command(&agy,"cmd.exe").raw_arg(format!("/d /s /c \"{boot}\"")).output().unwrap()};
    #[cfg(unix)]
    let run=f.command(&agy,"sh").args(["-c",boot]).output().unwrap();
    assert!(run.status.success() && String::from_utf8_lossy(&run.stdout).contains("injectSteps"),"{boot} {}",String::from_utf8_lossy(&run.stderr));
}
#[test]
fn bad_init_options_never_install_and_previews_never_link_skills() {
    let f=Fixture::new();
    let repo=f.project("options");
    put(&repo.join("plug.yaml"),"shape_version: 2\ntools: [{name: demo}]\n");
    put(&repo.join("tools/demo/SKILL.md"),"Sample");
    original_hook(&repo.join(".git/hooks/pre-commit"));
    let before=snapshot(&f.0);
    for args in [
        &["init","--pilot"][..], &["init","--pirnt"], &["init","--pilot","codex","--prnit"],
        &["init","--pilot","codex","--pilot","all"], &["init","--pilot","codex","elsewhere"],
        &["init","--link-skills","--pilot","--print"], &["init","--link-skills","--pilot="],
    ] {
        let out=f.plug(&repo,args);
        assert!(!out.status.success() && !out.stderr.is_empty(),"{args:?}");
        assert_eq!(snapshot(&f.0),before,"{args:?}");
    }
    for preview in ["--print","--dry-run"] {
        let out=f.plug(&repo,&["init","--pilot=codex","--link-skills",preview]);
        let text=String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && text.contains("--- codex ---") && !text.contains("--- claude ---"),"{text}");
        assert_eq!(snapshot(&f.0),before,"{preview}");
    }
    assert!(f.plug(&repo,&["init","--pilot=codex"]).status.success());
    assert!(repo.join(".codex/hooks.json").is_file());
    assert!(!repo.join(".mcp.json").exists() && !repo.join(".agents/plugins").exists());
    assert!(fs::read_dir(f.0.join("home")).unwrap().next().is_none());
}
#[test]
fn shared_hooks_and_global_overrides_keep_the_original_executable_hook() {
    let f=Fixture::new();
    let first=f.project("a");
    let second=f.project("b");
    let dir=f.0.join("team hooks");
    original_hook(&dir.join("pre-commit"));
    f.pass(&first,&["config","core.hooksPath",dir.to_str().unwrap()]);
    f.pass(&second,&["config","core.hooksPath","../team hooks"]);
    let invoke=|repo:&Path|{
        let out=f.git(repo,&["hook","run","pre-commit"]);
        assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("original-local-check"));
        (out.status.code(),out.stdout,out.stderr)
    };
    for repo in [&first,&second] {
        let before=invoke(repo);
        f.preview(repo,"team hooks/pre-commit");
        f.reject(repo,"external pre-commit");
        assert_eq!(before,invoke(repo));
    }
    // An inherited relative path may resolve inside each checkout, but the
    // installer has no authority to change the globally selected mechanism.
    let inherited=f.project("inherited");
    put(&f.0.join("global"),"[core]\n\thooksPath = global-hooks\n");
    original_hook(&inherited.join("global-hooks/pre-commit"));
    let before=invoke(&inherited);
    f.preview(&inherited,"global-hooks/pre-commit");
    f.reject(&inherited,"external pre-commit");
    assert_eq!(invoke(&inherited),before);
    // An explicit local path takes precedence over the global default.
    f.pass(&inherited,&["config","core.hooksPath","project-hooks"]);
    let result=f.plug(&inherited,&["init","--pilot","codex"]);
    assert!(result.status.success(),"{}",String::from_utf8_lossy(&result.stderr));
    assert!(fs::read_to_string(inherited.join("project-hooks/pre-commit")).unwrap().contains("gate precommit"));
    assert!(!inherited.join(".git/hooks/pre-commit").exists());
}
#[test]
fn hook_install_stays_in_the_selected_git_repository_even_with_inherited_git_env() {
    let f=Fixture::new();
    let a=f.project("outer");
    f.pass(&a,&["init","-q","B"]);
    f.pass(&a,&["init","-q","--bare","bare.git"]);
    fs::create_dir_all(a.join(".git/modules")).unwrap();
    f.pass(&a,&["init","-q","--separate-git-dir",a.join(".git/modules/C").to_str().unwrap(),"C"]);
    let git_dir=|dir:&Path|{
        let out=f.git(dir,&["rev-parse","--absolute-git-dir"]);
        assert!(out.status.success() && !out.stdout.is_empty());
        out.stdout
    };
    let outer=git_dir(&a);
    for (repo,rel) in [("B","B/.git/hooks"),("B","B/.githooks"),("B","B/not-yet/hooks"),
                       ("bare.git","bare.git/hooks"),("C",".git/modules/C/hooks")] {
        let b=a.join(repo);
        if let Some(custom)=rel.strip_prefix("B/").filter(|p|!p.starts_with(".git/")) {
            f.pass(&b,&["config","core.hooksPath",custom]);
        }
        f.pass(&a,&["config","core.hooksPath",rel]);
        let dir=a.join(rel);
        if rel=="B/.githooks" {original_hook(&dir.join("pre-commit"));}
        if rel=="B/not-yet/hooks" {assert!(!dir.exists());}
        let owner=git_dir(dir.ancestors().find(|p|p.is_dir()).unwrap());
        assert_eq!(owner,git_dir(&b),"{rel}");
        assert_ne!(owner,outer,"{rel}");
        let before=snapshot(&f.0);
        for inherited in [false,true] {
            for preview in [true,false] {
                let mut cmd=f.command(&a,env!("CARGO_BIN_EXE_plug"));
                cmd.args(["init","--pilot","codex"]);
                if inherited {
                    // The parent process names A even when Git starts inside B.
                    cmd.env("GIT_DIR",a.join(".git")).env("GIT_COMMON_DIR",a.join(".git")).env("GIT_WORK_TREE",&a);
                }
                if preview {cmd.arg("--print");}
                let out=cmd.output().unwrap();
                let text=String::from_utf8_lossy(if preview {&out.stdout}else{&out.stderr});
                assert_eq!(out.status.success(),preview,"{rel} inherited={inherited}: {text}");
                assert!(text.contains("another Git repository"),"{rel}: {text}");
                if preview {assert!(text.contains("pre-commit blocked"),"{rel}: {text}");}
                assert_eq!(before,snapshot(&f.0),"changed {rel}, inherited={inherited}, preview={preview}");
            }
        }
    }
    f.pass(&a,&["config","core.hooksPath",".githooks"]);
    let local=a.join(".githooks/pre-commit");
    f.preview(&a,".githooks/pre-commit");
    assert!(!local.exists());
    // A caller entering A from another repo must still resolve A's own config.
    let other=a.join("B");
    let out=f.command(&a,env!("CARGO_BIN_EXE_plug")).args(["init","--pilot","codex"])
        .env("GIT_DIR",other.join(".git")).env("GIT_COMMON_DIR",other.join(".git")).env("GIT_WORK_TREE",&other)
        .output().unwrap();
    assert!(out.status.success(),"{}",String::from_utf8_lossy(&out.stderr));
    assert!(fs::read_to_string(local).unwrap().contains("gate precommit"));
    assert!(!other.join("not-yet").exists());
}
#[test]
fn a_redirect_at_the_precommit_entry_is_rejected_before_writing() {
    let f=Fixture::new();
    let a=f.project("outer");
    f.pass(&a,&["init","-q","B"]);
    let b=a.join("B");
    let target=b.join(".git").join("hooks").join("pre-commit");
    original_hook(&target);
    let link=a.join(".git").join("hooks").join("pre-commit");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target,&link).unwrap();
    #[cfg(windows)]
    if let Err(e)=std::os::windows::fs::symlink_file(&target,&link) {
        // A junction at the final component still exercises reparse rejection
        // on Windows accounts without the file symlink privilege.
        assert_eq!(e.raw_os_error(),Some(1314));
        let out=Command::new("cmd.exe").args(["/d","/c","mklink","/J"]).arg(&link).arg(target.parent().unwrap()).output().unwrap();
        assert!(out.status.success(),"{}",String::from_utf8_lossy(&out.stderr));
    }
    f.preview(&a,"pre-commit blocked");
    f.reject(&a,"linked");
}
#[test]
fn worktree_reads_the_shared_location_but_must_not_install_into_it() {
    let f=Fixture::new();
    let main=f.project("primary");
    f.pass(&main,&["add","plug.yaml"]);
    f.pass(&main,&["-c","user.name=Fixture","-c","user.email=fixture@example.invalid","commit","-qm","synthetic"]);
    let linked=f.0.join("side");
    f.pass(&main,&["worktree","add","-q","--detach",linked.to_str().unwrap()]);
    original_hook(&main.join(".git/hooks/pre-commit"));
    f.preview(&linked,"primary/.git/hooks/pre-commit");
    f.reject(&linked,"external pre-commit");
    f.reject(&main,"external pre-commit");
    let hooks=snapshot(&main.join(".git/hooks"));
    f.pass(&main,&["config","core.hooksPath",".private-hooks"]);
    let installed=f.plug(&linked,&["init","--pilot","codex"]);
    assert!(installed.status.success(),"{}",String::from_utf8_lossy(&installed.stderr));
    assert!(linked.join(".private-hooks/pre-commit").is_file());
    assert!(!main.join(".private-hooks").exists());
    assert_eq!(hooks,snapshot(&main.join(".git/hooks")));
}
#[test]
fn local_validation_runs_once_after_the_gate_and_keeps_args_exit_code_and_backup() {
    let f=Fixture::new();
    let repo=f.project("ordinary");
    f.pass(&repo,&["add","plug.yaml"]);
    f.pass(&repo,&["-c","user.name=Fixture","-c","user.email=fixture@example.invalid","commit","-qm","synthetic"]);
    let dir=repo.join("local checks");
    f.pass(&repo,&["config","core.hooksPath","local checks"]);
    let hook=dir.join("pre-commit");
    original_hook(&hook);
    let body="#!/bin/sh\nprintf '%s|%s\\n' \"$1\" \"$2\" >&2\necho ran >> local-proof\nexit 42\n";
    put(&hook,body);
    put(&dir.join("pre-commit.before-entryplug"),"older");
    f.preview(&repo,"local checks/pre-commit");
    assert!(!repo.join("local-proof").exists());
    let run=||f.git(&repo,&["hook","run","pre-commit","--","arg with spaces","literal$var"]);
    let before=run();
    assert!(!before.status.success() && String::from_utf8_lossy(&before.stderr).contains("arg with spaces|literal$var"));
    for _ in 0..2 {
        let out=f.plug(&repo,&["init","--pilot","codex"]);
        assert!(out.status.success(),"{}",String::from_utf8_lossy(&out.stderr));
    }
    let after=run();
    assert_eq!(after.status.code(),before.status.code());
    assert_eq!(after.stderr,before.stderr,"{}",String::from_utf8_lossy(&after.stderr));
    assert_eq!(fs::read_to_string(dir.join("pre-commit.before-entryplug")).unwrap(),"older");
    assert_eq!(fs::read_to_string(dir.join("pre-commit-2.before-entryplug")).unwrap(),body);
    assert!(!dir.join("pre-commit-3.before-entryplug").exists());
    put(&repo.join("self/RULES.md"),"protected sample");
    f.pass(&repo,&["add","self/RULES.md"]);
    let blocked=run();
    assert!(!blocked.status.success() && String::from_utf8_lossy(&blocked.stderr).contains("protected path"));
    assert_eq!(fs::read_to_string(repo.join("local-proof")).unwrap().lines().count(),2);
}
#[test]
fn malformed_selected_inputs_never_publish_an_earlier_file_or_backup() {
    let f=Fixture::new();
    let repo=f.project("broken");
    original_hook(&repo.join(".git/hooks/pre-commit"));
    put(&repo.join(".git/hooks/pre-commit.before-entryplug"),"prior backup");
    put(&repo.join(".gitignore"),"local-only/\n");
    for (path,bad,reason) in [
        (".codex/config.toml","bad = [","invalid TOML"),
        (".codex/config.toml","mcp_servers = 3","invalid MCP table"),
        (".codex/config.toml","[mcp_servers.entryplug]\nargs = 'bad'","invalid MCP value"),
        (".codex/config.toml","[mcp_servers.entryplug]\ncommand = 42","invalid MCP value"),
        (".codex/hooks.json","{","invalid JSON"),
        (".mcp.json","{","invalid JSON"),
        (".mcp.json",r#"{"mcpServers":{"entryplug":{"args":[3]}}}"#,"invalid MCP arguments"),
        (".agents/plugins/entryplug/mcp_config.json","[]","configuration shape"),
        (".agents/plugins/entryplug/plugin.json","{","invalid JSON"),
        (".kb/mirrored.json","{","invalid mirror inventory"),
    ] {
        put(&repo.join(path),bad);
        f.reject(&repo,reason);
        fs::remove_file(repo.join(path)).unwrap();
    }
    // A pilot that wasn't selected should not block the installation.
    put(&repo.join(".mcp.json"),"{");
    assert!(f.plug(&repo,&["init","--pilot","codex"]).status.success());
    assert_eq!(fs::read_to_string(repo.join(".mcp.json")).unwrap(),"{");
    assert_eq!(fs::read_to_string(repo.join(".git/hooks/pre-commit.before-entryplug")).unwrap(),"prior backup");
}
#[test]
fn redirected_hook_and_client_directories_are_rejected_without_writes() {
    let f=Fixture::new();
    let external=f.0.join("external");
    original_hook(&external.join("pre-commit"));
    for (name,rel) in [("hook","redirected"),("client",".agents")] {
        let repo=f.project(name);
        let link=repo.join(rel);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&external,&link).unwrap();
        #[cfg(windows)]
        assert!(Command::new("cmd.exe").args(["/d","/c","mklink","/J"]).arg(&link).arg(&external).output().unwrap().status.success());
        if name=="hook" {
            f.pass(&repo,&["config","core.hooksPath",rel]);
            f.preview(&repo,"redirected/pre-commit");
        }
        f.reject(&repo,"linked");
        assert!(fs::read_to_string(external.join("pre-commit")).unwrap().contains("original-local-check"));
    }
}
#[cfg(windows)]
#[test]
fn late_rename_failure_reports_publication_and_converges_after_retry() {
    use std::os::windows::fs::OpenOptionsExt;
    let f=Fixture::new();
    let repo=f.project("locked");
    original_hook(&repo.join(".git/hooks/pre-commit"));
    let hooks=repo.join(".codex/hooks.json");
    put(&hooks,"{\"other\":\"keep\"}");
    // Allow reads but refuse replacement. Parsing succeeds on the same bytes.
    let held=fs::OpenOptions::new().read(true).share_mode(1|2).open(&hooks).unwrap();
    let out=f.plug(&repo,&["init","--pilot","codex"]);
    assert!(!out.status.success());
    let err=String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("Published") && err.contains("pre-commit") && err.contains("Incomplete") && err.contains(".codex/hooks.json"),"{err}");
    assert_eq!(fs::read_to_string(&hooks).unwrap(),"{\"other\":\"keep\"}");
    let backup=repo.join(".git/hooks/pre-commit.before-entryplug");
    assert!(fs::read_to_string(&backup).unwrap().contains("original-local-check"));
    drop(held);
    let result=f.plug(&repo,&["init","--pilot","codex"]);
    assert!(result.status.success(),"{}",String::from_utf8_lossy(&result.stderr));
    let data=fs::read_to_string(hooks).unwrap();
    assert!(data.contains("keep") && data.contains("gate prompt"));
    assert!(!repo.join(".git/hooks/pre-commit-2.before-entryplug").exists());
    assert!(fs::read_to_string(backup).unwrap().contains("original-local-check"));
}

// Keep the unrestricted junction case above. These extra cases require an
// actual file symlink and must never report a pass on a privilege error.
fn linked_neighbor(inherit:bool) {
    let f=Fixture::new();
    let a=f.project("primary");
    let b=f.project("other");
    for repo in [&a,&b] { f.pass(repo,&["config","core.hooksPath",".githooks"]); }
    let target=b.join(".githooks/pre-commit");
    original_hook(&target);
    let link=a.join(".githooks/pre-commit");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target,&link).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(&target,&link).expect("requires Windows file symlink permission");
    let before=snapshot(&f.0);
    for preview in [true,false] {
        let mut cmd=f.command(&a,env!("CARGO_BIN_EXE_plug"));
        if inherit {
            cmd.env("GIT_DIR",a.join(".git")).env("GIT_COMMON_DIR",a.join(".git")).env("GIT_WORK_TREE",&a);
        }
        cmd.args(["init","--pilot","codex"]);
        if preview {cmd.arg("--print");}
        let out=cmd.output().unwrap();
        assert_eq!(out.status.success(),preview);
        if preview {assert!(String::from_utf8_lossy(&out.stdout).contains("pre-commit blocked"));}
        assert_eq!(fs::read_link(&link).unwrap(),target);
        assert_eq!(snapshot(&f.0),before);
    }
}

#[test]
#[cfg_attr(windows,ignore="requires Windows file symlink permission")]
fn real_symlink_to_a_neighbor_hook_is_rejected() { linked_neighbor(false); }

#[test]
#[cfg_attr(windows,ignore="requires Windows file symlink permission")]
fn real_symlink_to_a_neighbor_hook_is_rejected_with_git_environment() { linked_neighbor(true); }
