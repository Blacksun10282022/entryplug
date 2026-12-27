//! One canonical memory, even when search roots overlap or a client stays open.
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
};

struct Project(PathBuf);
impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Project {
    fn new(config: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "memory-visibility-{}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_micros(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        let project = Self(dir);
        project.write("plug.yaml", &format!("shape_version: 2\n{config}\n"));
        project
    }
    fn write(&self, file: &str, text: &str) {
        let path = self.0.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.0.join(file)).unwrap()
    }
    fn cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_plug"));
        cmd.current_dir(&self.0)
            .env_remove("PLUG_ROOT")
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .arg("--root")
            .arg(&self.0)
            .args(args);
        cmd
    }
    fn run(&self, args: &[&str]) -> String {
        let result = self.cmd(args).output().unwrap();
        assert!(result.status.success(), "{args:?} {result:?}");
        String::from_utf8(result.stdout).unwrap()
    }
    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.run(args)).unwrap()
    }
    fn pointers(&self) -> Value {
        serde_json::from_str::<Value>(&self.read(".kb/memory-pointers.json")).unwrap()["entries"]
            .take()
    }
    fn post(&self, path: &str) -> String {
        let mut child = self
            .cmd(&["gate", "posttool"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let event = json!({"session_id":"fixture","cwd":self.0,"hook_event_name":"PostToolUse",
                           "tool_name":"Write","tool_input":{"file_path":self.0.join(path)}});
        writeln!(child.stdin.take().unwrap(), "{event}").unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    }
}

#[test]
fn pointers_leave_unknown_files_and_user_additions_alone() {
    let project = Project::new("");
    let dest = ".kb/memory-pointers.json";
    project.write("self/memory/team.md", "Example");
    for original in [
        "not json",
        r#"{"version":2,"relative_to":"project","entries":[]}"#,
        r#"{"version":1,"relative_to":"project","entries":[],"notes":"keep"}"#,
        r#"{"version":1,"relative_to":"project","entries":[{"key":"t","file":"t","sha256_lf":"abc","notes":"keep"}]}"#,
    ] {
        project.write(dest, original);
        let out = project.cmd(&["memory", "--pointers"]).output().unwrap();
        assert!(!out.status.success(), "{original}");
        assert_eq!(project.read(dest), original);
    }
}

#[test]
fn same_stem_files_keep_their_ids_but_get_separate_search_slots() {
    use std::collections::BTreeSet;
    let p = Project::new("corpus: library");
    let files = ["east", "north", "south", "west"].map(|part| format!("self/memory/{part}/README.md"));
    for file in &files {
        p.write(file, "atlasproject");
    }
    // A shared source ID still unites different corpus volumes, even when
    // that ID also happens to be a local file's display name.
    for volume in ["one", "two"] {
        p.write(&format!("library/{volume}.md"), "---\nid: README\n---\natlasproject\n");
    }
    let stats = p.run(&["index"]);
    assert!(stats.contains("total 5 docs / 6 chunks"), "{stats}");
    let expected: BTreeSet<_> = files.into_iter().collect();
    let page = |view, k| {
        p.json(&["search", "atlasproject", "--scope", "memory", "--view", view, "-k", k, "--json"])
    };
    let paths = |v: &Value| {
        v["rows"].as_array().unwrap().iter().map(|row| {
            assert_eq!(row["doc"], "README");
            assert_eq!(row["id"], "README#1");
            row["file"].as_str().unwrap().to_owned()
        }).collect::<BTreeSet<_>>()
    };
    let first = page("compact", "2");
    assert_eq!(first["next_view"], "more");
    let a = paths(&first);
    let b = paths(&page("more", "2"));
    assert!(a.is_disjoint(&b));
    assert_eq!(a.union(&b).cloned().collect::<BTreeSet<_>>(), expected);
    for view in ["compact", "spine"] {
        let result = page(view, "8");
        assert_eq!(paths(&result), expected);
        assert!(result.get("next_view").is_none());
    }
    let all = p.json(&["search", "atlasproject", "--scope", "all", "--per-doc", "1", "--json"]);
    assert_eq!(all["rows"].as_array().unwrap().len(), 5);
    assert!(all.get("next_view").is_none());
}

#[test]
fn spine_spends_one_slot_per_file_and_matches_the_text_timeline() {
    let p = Project::new("");
    for day in [2, 1] {
        p.write(&format!("self/records/2026-01-0{day}-dock.md"),
                "---\nkind: decision\nsituation: daymarker\nchosen: daymarker\n---\n## Basis\ndaymarker\n");
    }
    p.run(&["index"]);
    let args = ["search", "daymarker", "--view", "spine", "-k", "2"];
    let one = p.run(&[&args[..], &["--date-to", "2026-01-01"]].concat());
    assert!(one.trim_end().ends_with("spine showing 1/2"), "{one}");
    let text = p.run(&args);
    let result = p.json(&[&args[..], &["--json"]].concat());
    let rows = result["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["date"], "2026-01-01");
    assert_eq!(rows[1]["date"], "2026-01-02");
    assert_eq!(text.lines().count(), 3, "{text}");
    assert!(text.trim_end().ends_with("spine showing 2/4"), "{text}");
    for (line, row) in text.lines().zip(rows) {
        assert!(line.contains(row["file"].as_str().unwrap()));
    }
}

#[test]
fn clients_can_reuse_generated_keys_and_see_hot_changes() {
    let p = Project::new("memory: ./shared/notes/\nindex_md: shelf/current.md");
    let path = "shared/notes/limits/choice.MD";
    let page = "shelf/current.md";
    p.write(
        path,
        "---\r\ntitle: Indigo\r\nscope: project\r\n---\r\nsapphirelimit\r\n",
    );
    p.run(&["index"]);
    p.run(&["memory", "--pointers"]);
    let pointers = p.pointers();
    let hint = &pointers[0];
    assert_eq!(hint["file"], path);
    assert_eq!(hint["key"], "limits/choice.MD");
    let key = hint["key"].as_str().unwrap();
    let digest = hint["sha256_lf"].as_str().unwrap();
    let lookup = ["memory", "--resolve", key, "--expect", digest];
    assert_eq!(p.json(&lookup)["state"], "active");
    let mut server = p
        .cmd(&["mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = server.stdin.take().unwrap();
    let mut output = BufReader::new(server.stdout.take().unwrap());
    let mut refresh = || {
        let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"memory",
                          "arguments":{"key":key,"expect":digest}}});
        writeln!(input, "{call}").unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        serde_json::from_str::<Value>(text).unwrap()
    };
    assert_eq!(refresh()["state"], "active");
    p.write(
        path,
        "---\ntitle: Azure\nscope: future\nexpires: 2099-01-01\n---\nsapphirelimit",
    );
    let fresh = refresh();
    assert_eq!(fresh["state"], "changed");
    assert_eq!(fresh["scope"], "future");
    assert_eq!(fresh["expires"], "2099-01-01");
    assert!(!p.post(path).contains("failed"));
    assert!(p.read(page).contains("Azure") && !p.read(page).contains("Indigo"));
    assert_eq!(p.pointers()[0]["sha256_lf"], fresh["sha256_lf"]);
    p.write(path, "---\nstatus: withdrawn\n---\nsapphirelimit");
    assert_eq!(refresh()["state"], "unavailable");
    assert!(!p.post(path).contains("failed"));
    assert!(!p.read(page).contains(path));
    assert_eq!(p.pointers(), json!([]));
    assert_eq!(p.json(&["search", "sapphirelimit", "--json"])["total"], 0);
    assert_eq!(p.json(&lookup)["state"], "unavailable");
    assert_eq!(refresh()["state"], "unavailable");
    drop(input);
    assert!(server.wait().unwrap().success());
    p.write(path, "sapphirelimit");
    p.post(path);
    assert!(p.read(page).contains(path));
    fs::remove_file(p.0.join(path)).unwrap();
    p.post(path);
    assert!(!p.read(page).contains(path));
    assert_eq!(p.pointers(), json!([]));
}

#[test]
fn automatic_updates_leave_owner_edits_and_unrelated_inputs_alone() {
    let p = Project::new("");
    let leaf = "self/memory/choice.md";
    p.write(leaf, "ochrechoice");
    p.run(&["index"]);
    let edited = p.read("index.md") + "\nLocal annotations\n";
    p.write("index.md", &edited);
    p.write("self/records/neighbor.md", "separatesample");
    p.write(leaf, "---\nscope: session\n---\nochrechoice");
    assert!(p.post(leaf).contains("directory page preserved"));
    assert_eq!(p.read("index.md"), edited);
    assert_eq!(p.json(&["search", "ochrechoice", "--json"])["total"], 0);
    assert_eq!(p.json(&["search", "separatesample", "--json"])["total"], 0);
}

#[test]
fn books_and_corpus_never_supply_an_alternate_route_to_memory() {
    let parent = if cfg!(windows) { "LiBrArY" } else { "library" };
    let p = Project::new(&format!(
        "memory: library/notes\nbooks: ./{parent}\ncorpus: ./{parent}"
    ));
    for (leaf, header) in [
        ("expired.md", "expires: 2000-01-01"),
        ("old.md", "status: WITHDRAWN"),
        ("short.md", "scope: turn"),
        ("once.md", "scope: session"),
        (".draft.md", "status: verified"),
        ("retired/past.md", "status: verified"),
        ("nested/MeMoRy.MD", "status: verified"),
    ] {
        p.write(
            &format!("library/notes/{leaf}"),
            &format!("---\ntitle: Magenta\n{header}\n---\nrestrictedmarker"),
        );
    }
    p.write("library/notes/current.md", "lastingmarker");
    p.write("library/notes-neighbor/book.md", "neighboringmarker");
    p.run(&["index", "--books"]);
    p.run(&["memory", "--pointers"]);
    assert_eq!(p.pointers().as_array().unwrap().len(), 1);
    assert!(!p.read("index.md").contains("Magenta"));
    for scope in ["tools", "memory", "corpus", "books", "all"] {
        let count = |q| {
            p.json(&["search", q, "--scope", scope, "--json"])["total"]
                .as_u64()
                .unwrap()
        };
        assert_eq!(count("restrictedmarker"), 0, "{scope}");
        assert_eq!(
            count("lastingmarker"),
            u64::from(matches!(scope, "all" | "memory" | "tools")),
            "{scope}"
        );
        assert_eq!(
            count("neighboringmarker") > 0,
            matches!(scope, "all" | "books" | "corpus"),
            "{scope}"
        );
    }
    p.post("library/notes/.draft.md");
    assert_eq!(
        p.json(&["search", "restrictedmarker", "--scope", "all", "--json"])["total"],
        0
    );
    let history = p.run(&[
        "search",
        "restrictedmarker",
        "--scope",
        "all",
        "--history",
        "--json",
    ]);
    assert!(history.contains("old.md") && !history.contains(".draft.md"));
}
