//! Synthetic index and mirror regression fixtures. Everything lives under a fresh temporary root.
mod support;

use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Output, Stdio},
};

struct Lab(PathBuf);
impl Lab {
    fn new() -> Self {
        // A single Windows clock tick may be shared by concurrent test threads.
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let tmp = support::temp_dir().join(format!(
            "ep3-data-{}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&tmp).unwrap();
        let lab = Self(tmp.join("base"));
        for d in [
            ".kb",
            "self/records",
            "self/memory",
            "tools/demo",
            "proposals/pending",
        ] {
            fs::create_dir_all(lab.0.join(d)).unwrap();
        }
        lab.cfg("");
        lab
    }
    fn write(&self, path: &str, body: &str) {
        let p = self.0.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap();
    }
    fn cfg(&self, extra: &str) {
        self.write(
            "plug.yaml",
            &format!("shape_version: 2\ntools:\n  - name: demo\n{extra}\n"),
        );
    }
    fn call(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_plug"))
            .current_dir(&self.0)
            .env_remove("PLUG_ROOT")
            .args(args)
            .output()
            .unwrap()
    }
    fn json(&self, args: &[&str]) -> Value {
        let r = self.call(args);
        assert!(
            r.status.success() || (args[0] == "doctor" && r.status.code() == Some(1)),
            "{args:?} {} {}",
            String::from_utf8_lossy(&r.stderr),
            String::from_utf8_lossy(&r.stdout)
        );
        serde_json::from_slice(&r.stdout).unwrap()
    }
    fn index(&self) -> String {
        let r = self.call(&["index"]);
        let msg = String::from_utf8(r.stderr).unwrap();
        assert!(r.status.success(), "{msg}");
        msg
    }
    fn scalar(&self, sql: &str) -> String {
        Connection::open(self.0.join(".kb/state.sqlite"))
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }
    fn post(&self, rel: &str) {
        let mut p = Command::new(env!("CARGO_BIN_EXE_plug"))
            .current_dir(&self.0)
            .env_remove("PLUG_ROOT")
            .args(["gate", "posttool"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let data = json!({"session_id":"fixture","tool_name":"Write","tool_input":{"file_path":rel},"cwd":self.0});
        writeln!(p.stdin.take().unwrap(), "{data}").unwrap();
        assert!(p.wait().unwrap().success());
    }
}
impl Drop for Lab {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.0.parent().unwrap());
    }
}

#[test]
fn mirrors_adopt_equal_legacy_files_and_preserve_local_edits_and_neighbors() {
    let l = Lab::new();
    let skill = ".agents/skills/demo/SKILL.md";
    l.write("tools/demo/SKILL.md", "one");
    l.write(skill, "one");
    l.write(
        ".kb/mirrored.json",
        r#"[".agents/skills/demo",".","..","self/records","../outside"]"#,
    );
    l.write("self/records/anchor.md", "safe");
    l.write("../outside/SKILL.md", "safe");
    l.write(".agents/skills/demo/notes.md", "safe");
    l.index();
    let manifest: Value =
        serde_json::from_slice(&fs::read(l.0.join(".kb/mirrored.json")).unwrap()).unwrap();
    assert_eq!(manifest[skill].as_str().unwrap().len(), 64);
    l.write("tools/demo/SKILL.md", "two");
    l.index();
    assert_eq!(fs::read_to_string(l.0.join(skill)).unwrap(), "two");
    l.write(skill, "my edits");
    l.write("tools/demo/SKILL.md", "three");
    assert!(l.index().contains("locally edited"));
    l.cfg("exclude: ['tools/demo/SKILL.md']");
    l.index();
    assert_eq!(fs::read_to_string(l.0.join(skill)).unwrap(), "my edits");
    for path in [
        "self/records/anchor.md",
        "../outside/SKILL.md",
        ".agents/skills/demo/notes.md",
    ] {
        assert_eq!(fs::read_to_string(l.0.join(path)).unwrap(), "safe");
    }
    assert!(!l.0.join(".claude/skills/demo/SKILL.md").exists());
    assert!(!l.0.join(".agents/skills/demo/agents/openai.yaml").exists());
}

#[test]
fn unsafe_mirror_paths_and_protected_copies_are_never_written() {
    let l = Lab::new();
    l.write("tools/demo/SKILL.md", "source");
    l.write("../outside/demo/SKILL.md", "safe");
    let absolute =
        l.0.parent()
            .unwrap()
            .join("outside")
            .to_string_lossy()
            .replace('\\', "/");
    for d in [
        ".",
        "..",
        "../outside",
        "self/facts",
        "tools/demo",
        absolute.as_str(),
    ] {
        l.cfg(&format!("pilots:\n  codex:\n    skills: '{d}'"));
        assert!(!l.call(&["index"]).status.success(), "{d}");
    }
    l.write(
        "plug.yaml",
        "shape_version: 2\ntools:\n  - name: ../outside\n    path: tools/demo\n",
    );
    assert!(!l.call(&["index"]).status.success());
    assert_eq!(
        fs::read_to_string(l.0.join("../outside/demo/SKILL.md")).unwrap(),
        "safe"
    );
    assert!(!l.0.join("self/facts/demo/SKILL.md").exists());
    l.cfg("protect: ['.agents/skills/demo/SKILL.md']");
    assert!(!l.call(&["index"]).status.success());
    assert!(!l.0.join(".agents/skills/demo/SKILL.md").exists());
    l.cfg("");
    #[cfg(unix)]
    std::os::unix::fs::symlink(l.0.parent().unwrap().join("outside"), l.0.join(".agents")).unwrap();
    #[cfg(windows)]
    if let Err(e) = std::os::windows::fs::symlink_dir(
        l.0.parent().unwrap().join("outside"),
        l.0.join(".agents"),
    ) {
        if e.raw_os_error() == Some(1314) {
            return;
        }
        panic!("{e}");
    }
    assert!(!l.call(&["index"]).status.success());
    assert!(!l.0.join("../outside/skills/demo/SKILL.md").exists());
}

#[test]
fn refresh_revokes_unchanged_proposals_spills_aliases_and_memory() {
    use sha2::{Digest, Sha256};
    let l = Lab::new();
    let config = "logs: logs\naliases: aliases.yaml\nmemory: self/memory/";
    l.cfg(config);
    l.write(
        "tools/demo/dict/in.md",
        "---\ntitle: hiddenlabel\naliases: [hiddenalias]\n---\n",
    );
    l.write("aliases.yaml", "manualalias: [otheralias]\n");
    l.write(
        "tools/demo/playbooks/example.md",
        "---\ntitle: hiddenplay\n---\n",
    );
    l.write("self/memory/local.md", "memory");
    l.write(
        "proposals/pending/check.md",
        "---\ntarget: self/facts/reserved.md\n---\n## Why\nprivatepending\n",
    );
    let hash = &hex::encode(Sha256::digest(b"privatespill"))[..12];
    l.write(&format!("logs/粘贴/{hash}.txt"), "privatespill");
    l.write(
        "logs/2020-01-05.md",
        &format!("## 10:00 · codex · 主人\n\npreview\n_(长文本全文见 \x60粘贴/{hash}.txt\x60)_\n"),
    );
    l.index();
    let aliases = "SELECT value FROM meta WHERE key='aliases'";
    let pages = "SELECT COALESCE(group_concat(body),'') FROM passage_text";
    let playbooks = l.0.join("tools/demo/playbooks/INDEX.md");
    assert!(l.scalar(aliases).contains("hiddenalias") && l.scalar(aliases).contains("manualalias"));
    assert!(l.scalar(pages).contains("privatepending") && l.scalar(pages).contains("privatespill"));
    assert!(fs::read_to_string(&playbooks).unwrap().contains("check.md"));
    l.cfg(&format!("{config}\nexclude: ['self/facts/**','logs/粘贴/**','self/memory/local.md','tools/demo/dict/**','aliases.yaml','tools/demo/playbooks/example.md']"));
    assert_eq!(
        l.json(&["search", "privatepending", "--scope", "proposals", "--json"])["total"],
        0
    );
    l.index();
    assert_eq!(l.scalar(aliases), "{}");
    assert!(!l.scalar(pages).contains("preview") && !l.scalar(pages).contains(hash));
    assert!(
        !l.scalar(pages).contains("privatepending") && !l.scalar(pages).contains("privatespill")
    );
    let idx = fs::read_to_string(&playbooks).unwrap();
    assert!(!idx.contains("hiddenplay") && !idx.contains("check.md"));
    let audit = l.json(&["memory", "--details", "--pointers"]);
    assert_eq!(audit["shared"], 0);
    assert!(!fs::read_to_string(l.0.join(".kb/memory-pointers.json"))
        .unwrap()
        .contains("local.md"));
    l.cfg(config);
    l.index();
    assert!(l.scalar(pages).contains("privatepending") && l.scalar(pages).contains("privatespill"));
}

#[test]
fn extensions_keep_independent_outcomes_and_only_unique_supersession_targets_are_hidden() {
    let l = Lab::new();
    let note = |id: &str, fields: &str| {
        l.write(
            &format!("self/records/{id}.md"),
            &format!("---\nsituation: sample\n{fields}\n---\n{id}\n"),
        )
    };
    note(
        "2001-01-01-open",
        "tool: demo\nverdict: verify\ndue: 2001-01-02",
    );
    note("2001-01-02-independent","kind: note\nextends: 2001-01-01-open\nchosen: own choice\noutcome: independent\ndue: 2999-01-01");
    note(
        "2001-01-03-untouched",
        "kind: note\nsupersedes: wrong/2001-01-01-open.md",
    );
    note("2001-01-04-one", "kind: note");
    note("2001-01-05-two", "kind: note");
    note(
        "2001-01-06-current",
        "kind: note\nsupersedes:\n  - 2001-01-04-one\n  - records/2001-01-05-two.md",
    );
    l.index();
    let hidden="SELECT group_concat(doc,',') FROM (SELECT doc FROM records WHERE superseded_by<>'' ORDER BY file)";
    assert_eq!(l.scalar(hidden), "2001-01-04-one,2001-01-05-two");
    let review = || l.json(&["review", "--since", "2001-01-01", "--json"]);
    let r = review();
    assert_eq!(r["evidence"]["superseded_records"], 2);
    assert_eq!(r["evidence"]["active_amendments"], 0);
    assert_eq!(r["evidence"]["unresolved_active_choices"], 1);
    assert_eq!(r["overdue_decisions"].as_array().unwrap().len(), 1);
    assert_eq!(
        r["recent_records"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["file"].as_str().unwrap().ends_with("open.md"))
            .unwrap()["outcome"],
        ""
    );
    assert!(l.json(&["status", "--json"])["due_line"]
        .as_str()
        .unwrap()
        .contains("1 due"));
    let due = || {
        l.json(&["doctor", "--json"])["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == "unchecked_outcomes")
            .unwrap()["evidence"][0]["value"]
            .clone()
    };
    assert_eq!(due(), 1);
    note(
        "2001-01-07-change",
        "kind: note\namends: 2001-01-01-open\noutcome: settled",
    );
    l.index();
    assert_eq!(review()["overdue_decisions"], json!([]));
    assert!(l.json(&["status", "--json"])["due_line"].is_null());
    assert_eq!(due(), 0);
    Connection::open(l.0.join(".kb/state.sqlite"))
        .unwrap()
        .execute(
            "UPDATE records SET doc='2001-01-04-one' WHERE file LIKE '%untouched.md'",
            [],
        )
        .unwrap();
    l.index();
    assert_eq!(l.scalar(hidden), "2001-01-05-two");
}

#[test]
fn posttool_preserves_prior_rows_on_invalid_input_and_obeys_scope() {
    let l = Lab::new();
    let path = "self/records/2001-01-01-entry.md";
    l.write(path, "---\nkind: note\nsituation: before\n---\n");
    l.index();
    let title = "SELECT situation FROM records";
    l.write(path, "---\nkind: note\nsituation: after\n---\n");
    l.post(".\\self\\records\\2001-01-01-entry.md");
    assert_eq!(l.scalar(title), "after");
    fs::remove_file(l.0.join(path)).unwrap();
    fs::create_dir(l.0.join(path)).unwrap();
    l.post(path);
    assert_eq!(l.scalar(title), "after");
    fs::remove_dir(l.0.join(path)).unwrap();
    l.write(path, "---\nkind: note\nsituation: blocked\n---\n");
    l.write("plug.yaml", "shape_version: 999\n");
    l.post(path);
    assert_eq!(l.scalar(title), "after");
    l.cfg("");
    let rejected = "proposals/rejected/example.md";
    l.write(rejected, "---\ntarget: other.md\n---\n## Why\noutside\n");
    l.post(rejected);
    assert_eq!(
        l.scalar("SELECT CAST(count(*) AS TEXT) FROM files WHERE area='proposal'"),
        "0"
    );
    fs::remove_file(l.0.join(path)).unwrap();
    l.post(path);
    assert_eq!(l.scalar("SELECT CAST(count(*) AS TEXT) FROM records"), "0");
}

#[test]
fn revoking_the_physical_archive_drops_its_virtual_rows_without_editing_messages() {
    let l = Lab::new();
    let db = Connection::open(l.0.join(".kb/archive-v3.sqlite")).unwrap();
    db.execute_batch("PRAGMA user_version=37; CREATE TABLE trace_controls(id TEXT, isolated INTEGER, paused INTEGER); CREATE TABLE trace_isolated(id TEXT);
        CREATE TABLE messages(id TEXT,pilot TEXT,at TEXT,role TEXT,kind TEXT,body TEXT,status TEXT);
        INSERT INTO messages VALUES('sample','codex','2020-01-02T10:00:00','user','prompt','uniquehiddenbody','complete');").unwrap();
    let n = "SELECT CAST(count(*) AS TEXT) FROM files WHERE area='archive'";
    l.index();
    assert_eq!(l.scalar(n), "1");
    l.cfg("exclude: ['.kb/archive-v3.sqlite']");
    l.index();
    assert_eq!(l.scalar(n), "0");
    let intact: String = db
        .query_row("SELECT body FROM messages", [], |r| r.get(0))
        .unwrap();
    assert_eq!(intact, "uniquehiddenbody");
    l.cfg("");
    l.index();
    assert_eq!(l.scalar(n), "1");
}

#[test]
fn explicit_user_skills_remain_under_isolated_home_and_keep_user_edits() {
    let l = Lab::new();
    let home = l.0.parent().unwrap().join("isolated-home");
    fs::create_dir(&home).unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_plug"))
            .current_dir(&l.0)
            .env_remove("PLUG_ROOT")
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .args(["init", "--pilot", "codex", "--link-skills"])
            .output()
            .unwrap()
    };
    let target = home.join(".agents/skills/demo/SKILL.md");
    l.write("tools/demo/SKILL.md", "base");
    l.cfg("exclude: ['tools/demo/SKILL.md']");
    assert!(run().status.success());
    assert!(!target.exists());
    l.cfg("");
    assert!(run().status.success());
    assert_eq!(fs::read_to_string(&target).unwrap(), "base");
    // A global opt-in must never make a manual automatic or switch another project's output.
    let folder = target.parent().unwrap();
    let origin = folder.join("entryplug-origin.json");
    let data: Value = serde_json::from_slice(&fs::read(&origin).unwrap()).unwrap();
    assert_eq!(data["products"], json!(l.0.join("work").join("demo")));
    assert_eq!(fs::read_to_string(folder.join("agents/openai.yaml")).unwrap(),"policy:\n  allow_implicit_invocation: false\n");
    fs::write(&origin, "owner data").unwrap();
    assert!(run().status.success());
    assert_eq!(fs::read_to_string(&origin).unwrap(),"owner data");
    fs::write(&target, "local edit").unwrap();
    let result = run();
    assert!(
        result.status.success() && String::from_utf8_lossy(&result.stdout).contains("preserved")
    );
    assert_eq!(fs::read_to_string(&target).unwrap(), "local edit");
    l.cfg("pilots:\n  codex:\n    skills: .agents/skills\n    user_skills: '~/../escape'");
    assert!(!run().status.success());
    assert!(!home.parent().unwrap().join("escape").exists());
    l.cfg("pilots:\n  codex:\n    skills: .agents/skills\n    user_skills: '~/other/skills'");
    let outside = home.parent().unwrap().join("outside");
    fs::create_dir(&outside).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, home.join("other")).unwrap();
    #[cfg(windows)]
    if let Err(e) = std::os::windows::fs::symlink_dir(&outside, home.join("other")) {
        if e.raw_os_error() == Some(1314) {
            return;
        }
        panic!("{e}");
    }
    assert!(!run().status.success());
    assert!(!outside.join("skills/demo/SKILL.md").exists());
}

#[test]
fn excluded_proposals_leave_no_hot_index_rows_or_stale_warnings() {
    let l=Lab::new();
    let file="proposals/pending/change.md";
    l.cfg("exclude: ['self/facts/**']");
    l.index();
    let save=|target:&str| {
        l.write(file,&format!("---\ntarget: {target}\nbase: new\nfrom: fixture\n---\n## Why\nproposalcanary\n"));
        l.post(file);
    };
    for target in ["self/facts/secret.md","self/records/../facts/secret.md"] {
        save("self/style.md");
        assert_eq!(l.json(&["search","proposalcanary","--scope","proposals","--json"])["total"],1);
        save(target);
        for sql in [
            "SELECT CAST(count(*) AS TEXT) FROM files WHERE area='proposal'",
            "SELECT CAST(count(*) AS TEXT) FROM chunks WHERE scope='proposals'",
            "SELECT CAST(count(*) AS TEXT) FROM passage_text WHERE body LIKE '%proposalcanary%'",
            "SELECT CAST(count(*) AS TEXT) FROM fts WHERE fts MATCH 'proposalcanary'",
        ] {
            assert_eq!(l.scalar(sql),"0","{sql}");
        }
        let search=l.json(&["search","proposalcanary","--scope","proposals","--json"]);
        assert_eq!(search["total"],0);
        assert_eq!(search["stale"],Value::Null);
    }
}

#[test]
fn check_uses_review_dates_for_notes_replacements_and_amendments() {
    let l=Lab::new();
    l.cfg("numbers: self/numbers.md");
    let note=|id:&str,fields:&str|l.write(&format!("self/records/2001-01-01-{id}.md"),
        &format!("---\nsituation: demo\n{fields}\n---\nsample\n"));
    for slug in ["settled","deferred","previous","still-open"] {
        note(slug,"tool: demo\nverdict: pending\ndue: 2001-01-02");
    }
    note("replace","kind: note\nsupersedes: [records/2001-01-01-previous.md, other/2001-01-01-still-open.md]");
    note("settle","kind: note\namends: 2001-01-01-settled.md\noutcome: settled");
    note("defer","kind: note\namends: 2001-01-01-deferred.md\ndue: 2999-01-01");
    note("remind","kind: note\ndue: 2001-01-03");
    l.index();
    let output=l.call(&["check","--no-expire"]);
    let text=String::from_utf8(output.stdout).unwrap();
    let warnings=text.lines().filter(|s|s.contains("has no outcome")).collect::<Vec<_>>();
    assert_eq!(warnings.len(),2,"{text}");
    for id in ["still-open","remind"] {
        assert!(warnings.iter().any(|s|s.contains(id)),"{text}");
    }
    let page=fs::read_to_string(l.0.join("self/numbers.md")).unwrap();
    assert!(page.contains("outcome pending 2"),"{page}");
    assert_eq!(l.json(&["review","--since","2001-01-01","--json"])["overdue_decisions"].as_array().unwrap().len(),2);
}

#[test]
fn generated_reports_cannot_replace_sources_or_escape_the_project() {
    for forbidden in ["self/RULES.md","self/records/source.md","private.md","saved.md","../outside.md"] {
        let l=Lab::new();
        l.cfg(&format!("index_md: {forbidden}\nnumbers: {forbidden}\nexclude: [private.md]\nprotect: [saved.md]"));
        l.write(forbidden,"keep");
        assert!(!l.call(&["index"]).status.success(),"{forbidden}");
        let check=l.call(&["check","--no-expire"]);
        assert!(!check.status.success() && String::from_utf8_lossy(&check.stdout).contains("report path"),"{forbidden}");
        assert_eq!(fs::read_to_string(l.0.join(forbidden)).unwrap(),"keep");
    }
}

#[test]
fn publishing_reports_detaches_hard_links_instead_of_truncating_the_source() {
    let l=Lab::new();
    l.cfg("numbers: self/numbers.md");
    l.write("original","preserve this source");
    l.write("tools/demo/playbooks/one.md","one");
    let reports=["index.md","self/numbers.md","tools/demo/playbooks/INDEX.md"];
    for file in reports {fs::hard_link(l.0.join("original"),l.0.join(file)).unwrap();}
    l.index();
    l.call(&["check","--no-expire"]);
    assert_eq!(fs::read_to_string(l.0.join("original")).unwrap(),"preserve this source");
    for file in reports {
        let report=fs::read_to_string(l.0.join(file)).unwrap();
        assert!(report.starts_with("# "),"{file} {report}");
    }
}

#[cfg(unix)]
#[test]
fn report_destinations_never_follow_a_linked_directory() {
    let l=Lab::new();
    l.cfg("index_md: elsewhere/readme.md\nnumbers: elsewhere/numbers.md");
    let target=l.0.parent().unwrap().join("external");
    fs::create_dir(&target).unwrap();
    std::os::unix::fs::symlink(&target,l.0.join("elsewhere")).unwrap();
    assert!(!l.call(&["index"]).status.success());
    assert!(!l.call(&["check","--no-expire"]).status.success());
    assert_eq!(fs::read_dir(target).unwrap().count(),0);
}

impl Lab {
    fn init_pilot(&self,pilot:&str) -> Output {
        let home=self.0.parent().unwrap().join("home");
        fs::create_dir_all(&home).unwrap();
        Command::new(env!("CARGO_BIN_EXE_plug")).current_dir(&self.0)
            .env("PLUG_BIN","new/plug.exe").env_remove("PLUG_ROOT")
            .env("HOME",&home).env("USERPROFILE",&home).env("CODEX_HOME",home.join(".codex"))
            .args(["init","--pilot",pilot]).output().unwrap()
    }
    fn read(&self,path:&str)->String {fs::read_to_string(self.0.join(path)).unwrap()}
}

#[test]
fn pilot_upgrades_preserve_other_hooks_inline_comments_and_local_server_options() {
    let l=Lab::new();
    for path in [".codex/hooks.json",".claude/settings.json"] {
        l.write(path,&json!({"hooks":{"Stop":[{"hooks":[
            {"type":"command","command":"old/plug.exe gate stop","timeout":42,"notes":"keep"},
            {"type":"command","command":"custom gate stop"}]}]},"custom":true}).to_string());
    }
    let agy=".agents/plugins/entryplug";
    l.write(&format!("{agy}/hooks.json"),&json!({"prompt-router":{"PreInvocation":[
        {"command":"old/plug.exe gate prompt"},{"command":"custom handler"}]},"other":true}).to_string());
    for path in [".mcp.json",&format!("{agy}/mcp_config.json")] {
        l.write(path,&json!({"mcpServers":{"entryplug":{"command":"old","env":{"LOCAL":"keep"},"enabled":false},"other":{}}}).to_string());
    }
    l.write(".codex/config.toml","# owner\n[mcp_servers.entryplug]\ncommand = 'old' # inline\nargs = []\nenabled = false\n[mcp_servers.entryplug.env]\nLOCAL = 'keep'\n");
    for _ in 0..2 {
        let o=l.init_pilot("all");
        assert!(o.status.success(),"{}",String::from_utf8_lossy(&o.stderr));
    }
    for path in [".codex/hooks.json",".claude/settings.json"] {
        let data:Value=serde_json::from_str(&l.read(path)).unwrap();
        let hooks=data["hooks"]["Stop"][0]["hooks"].as_array().unwrap();
        assert_eq!(hooks.len(),2);
        assert!(hooks[0]["command"].as_str().unwrap().contains("new/plug.exe"));
        assert_eq!(hooks[0]["timeout"],42);
        assert_eq!(hooks[0]["notes"],"keep");
        assert_eq!(hooks[1]["command"],"custom gate stop");
        assert_eq!(data["custom"],true);
    }
    let hooks:Value=serde_json::from_str(&l.read(&format!("{agy}/hooks.json"))).unwrap();
    assert_eq!(hooks["prompt-router"]["PreInvocation"][1]["command"],"custom handler");
    assert_eq!(hooks["other"],true);
    for path in [".mcp.json",&format!("{agy}/mcp_config.json")] {
        let data:Value=serde_json::from_str(&l.read(path)).unwrap();
        assert!(data["mcpServers"]["other"].is_object());
        let server=&data["mcpServers"]["entryplug"];
        assert_eq!(server["command"],"new/plug.exe");
        assert_eq!(server["enabled"],false);
        assert_eq!(server["env"]["LOCAL"],"keep");
    }
    let raw=l.read(".codex/config.toml");
    assert!(raw.contains("# owner") && raw.contains("# inline"),"{raw}");
    let config:toml::Value=toml::from_str(&raw).unwrap();
    let server=&config["mcp_servers"]["entryplug"];
    assert_eq!(server["command"].as_str(),Some("new/plug.exe"));
    assert_eq!(server["enabled"].as_bool(),Some(false));
    assert_eq!(server["env"]["LOCAL"].as_str(),Some("keep"));
}

#[test]
fn broken_client_files_are_never_reset_to_defaults() {
    for (pilot,path,text) in [("codex",".codex/config.toml","bad = ["),
        ("codex",".codex/hooks.json","{"),("claude",".claude/settings.json","{\"permissions\":false}"),
        ("claude",".mcp.json","{ \"other\": true, }"),("agy",".agents/plugins/entryplug/mcp_config.json","[]")] {
        let l=Lab::new();
        l.write(path,text);
        let result=l.init_pilot(pilot);
        assert!(!result.status.success() && !result.stderr.is_empty(),"{path}");
        assert_eq!(l.read(path),text);
    }
}

#[test]
fn precommit_custom_wrappers_and_earlier_backups_survive_reinstallation() {
    let l=Lab::new();
    // The installer now asks Git to resolve the effective hook location.
    assert!(Command::new("git").current_dir(&l.0).args(["init","-q"]).status().unwrap().success());
    let hook=".git/hooks/pre-commit";
    let bak=".git/hooks/pre-commit.before-entryplug";
    let wrapper="#!/bin/sh\ncustom check && plug gate precommit\n";
    l.write(hook,wrapper);
    l.write(bak,"earlier");
    assert!(l.init_pilot("codex").status.success());
    assert_eq!(l.read(hook),wrapper);
    assert_eq!(l.read(bak),"earlier");
    l.write(hook,"another checker");
    assert!(l.init_pilot("codex").status.success());
    assert!(l.read(hook).contains("gate precommit"));
    assert_eq!(l.read(bak),"earlier");
    assert!(fs::read_dir(l.0.join(".git/hooks")).unwrap().flatten()
        .any(|f|fs::read_to_string(f.path()).unwrap()=="another checker"));
}

#[test]
fn unverified_previews_and_detached_books_cannot_survive_in_a_running_mcp() {
    use std::io::{BufRead,BufReader};
    use sha2::{Digest,Sha256};
    let l=Lab::new();
    let body="attachmentcanary";
    let hash=hex::encode(Sha256::digest(body));
    let spill=format!("粘贴/{}.txt",&hash[..12]);
    let daily=format!("## 10:00 · codex · 主人\n\npreviewcanary\n_(长文本全文见 \x60{spill}\x60)_\n## 10:01 · codex · 主人\n\nsiblingcanary\n");
    for dir in ["journals","alternate"] {l.write(&format!("{dir}/2026-03-01.md"),&daily);}
    l.write("books/example.md","bookcanary\n");
    let mounted="logs: journals\nbooks: books";
    l.cfg(mounted);
    l.index();
    let mut process=Command::new(env!("CARGO_BIN_EXE_plug")).current_dir(&l.0).env_remove("PLUG_ROOT")
        .arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut out=BufReader::new(process.stdout.take().unwrap());
    let mut request=|word:&str,scope:&str,count:u64| {
        let req=json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"search",
            "arguments":{"query":word,"scope":scope,"history":true,"format":"json"}}});
        writeln!(process.stdin.as_mut().unwrap(),"{req}").unwrap();
        let mut line=String::new();
        out.read_line(&mut line).unwrap();
        let response:Value=serde_json::from_str(&line).unwrap();
        let data:Value=serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(data["total"],count,"{word} {line}");
        let cli=l.json(&["search",word,"--scope",scope,"--history","--json","--no-stale"]);
        assert_eq!(cli["total"],count,"{word} {cli}");
        data
    };
    let parity=||l.json(&["doctor","--json"])["checks"].as_array().unwrap().iter()
        .find(|c|c["id"]=="index_parity").unwrap()["status"].clone();
    request("previewcanary","logs",0);
    request("siblingcanary","logs",1);
    request("bookcanary","all",1);
    l.cfg("logs: journals\nexclude: ['logs/粘贴/**']");
    request("previewcanary","logs",0);
    request("bookcanary","books",0);
    let detached=request("bookcanary","all",0);
    assert!(detached["stale"].is_null(),"{detached}");
    assert!(l.0.join("books/example.md").is_file());
    assert!(l.0.join(".kb/books.sqlite").is_file());
    l.cfg(mounted);
    l.write(&format!("journals/{spill}"),body);
    l.index();
    request(body,"logs",1);
    l.cfg(&format!("{mounted}\nexclude: ['journals/粘贴/**']"));
    request(body,"logs",0);
    l.cfg("logs: alternate\nbooks: books");
    request(body,"logs",0);
    l.index();
    assert_eq!(parity(),"verified");
    l.cfg(mounted);
    l.index();
    request(body,"logs",1);
    for delete in [false,true] {
        let path=l.0.join("journals").join(&spill);
        if delete {fs::remove_file(&path).unwrap();} else {fs::write(&path,"changed").unwrap();}
        let revoked=request(body,"logs",0);
        assert!(revoked["stale"].is_string());
        assert_eq!(parity(),"failed");
        l.index();
        assert_eq!(parity(),"verified");
        assert!(request(body,"logs",0)["stale"].is_null());
        for sql in [
            "SELECT CAST(count(*) AS TEXT) FROM chunks WHERE excerpt LIKE '%canary%' AND excerpt NOT LIKE '%sibling%'",
            "SELECT CAST(count(*) AS TEXT) FROM passage_text WHERE body LIKE '%attachmentcanary%' OR body LIKE '%previewcanary%'",
            "SELECT CAST(count(*) AS TEXT) FROM fts WHERE fts MATCH 'attachmentcanary OR previewcanary'",
        ] {assert_eq!(l.scalar(sql),"0","{sql}");}
        fs::write(&path,body).unwrap();
        l.index();
        request(body,"logs",1);
    }
    l.cfg(&format!("{mounted}\nexclude: ['books/**']"));
    assert!(l.call(&["index","--full"]).status.success());
    request("bookcanary","all",0);
    assert!(l.0.join("books/example.md").is_file());
    drop(process.stdin.take());
    assert!(process.wait().unwrap().success());
}

#[test]
fn scoped_search_rechecks_permissions_and_only_warns_about_the_requested_scope() {
    use std::io::{BufRead,BufReader};
    let l=Lab::new();
    let config="corpus:\n  - path: corpus/clean\n    tool: demo\n    sub: clean";
    l.cfg(config);
    let note="corpus/clean/disguised.md";
    l.write(note,"---\nkind: memory:verified\ntitle: disguised\n---\nscopedcanary\n");
    l.write("self/memory/real.md","---\nstatus: verified\n---\nscopedcanary\n");
    l.write("self/records/first.md","---\nkind: note\n---\nscopedcanary\n");
    l.write("self/records/second.md","---\nkind: note\n---\nscopedcanary\n");
    l.index();
    let mut process=Command::new(env!("CARGO_BIN_EXE_plug")).current_dir(&l.0).env_remove("PLUG_ROOT")
        .arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut out=BufReader::new(process.stdout.take().unwrap());
    let mut check=|scope:&str,expected:u64,stale:bool| {
        let req=json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"search",
            "arguments":{"query":"scopedcanary","scope":scope,"format":"json"}}});
        writeln!(process.stdin.as_mut().unwrap(),"{req}").unwrap();
        let mut line=String::new();
        out.read_line(&mut line).unwrap();
        let response:Value=serde_json::from_str(&line).unwrap();
        let data:Value=serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(data["total"],expected,"{scope} {line}");
        assert_eq!(data["stale"].is_string(),stale,"{scope} {line}");
        let cli=l.json(&["search","scopedcanary","--scope",scope,"--json"]);
        assert_eq!(cli["rows"],data["rows"]);
        assert_eq!(cli["stale"],data["stale"]);
    };
    check("memory",1,false);
    check("tools",3,false);
    check("all",4,false);
    fs::remove_file(l.0.join(note)).unwrap();
    check("memory",1,false);
    check("tools",3,false);
    check("corpus",0,true);
    check("all",3,true);
    fs::remove_file(l.0.join("self/records/first.md")).unwrap();
    l.write("self/records/second.md","redacted");
    l.cfg(&format!("{config}\nexclude: ['self/memory/**']"));
    for scope in ["tools","tools,logs","memory","all"] {check(scope,0,true);}
    drop(process.stdin.take());
    assert!(process.wait().unwrap().success());
}
