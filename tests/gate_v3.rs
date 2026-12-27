use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

static CTR: AtomicUsize = AtomicUsize::new(0);

fn plug_bin() -> PathBuf { PathBuf::from(env!("CARGO_BIN_EXE_plug")) }
fn repo_root() -> PathBuf { PathBuf::from(env!("CARGO_MANIFEST_DIR")) }

fn clean_canon(p: &Path) -> PathBuf {
    let c = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = c.to_string_lossy();
    PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s))
}

fn mktemp(tag: &str) -> PathBuf {
    let id = CTR.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("ep3-gate-{}-{}-{}", tag, std::process::id(), id));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    clean_canon(&dir)
}

fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for ent in fs::read_dir(src).unwrap().flatten() {
        let s = ent.path();
        let d = dst.join(ent.file_name());
        if s.is_dir() {
            if !matches!(ent.file_name().to_str(), Some(".kb" | ".claude" | ".agents" | ".codex" | ".git")) {
                copy_dir(&s, &d);
            }
        } else {
            fs::copy(&s, &d).unwrap();
        }
    }
}

fn run_plug(cwd: &Path, args: &[&str], stdin: Option<&str>, env_add: &[(&str, &str)], env_drop: &[&str]) -> Output {
    let mut cmd = Command::new(plug_bin());
    cmd.args(args).current_dir(cwd).stdout(Stdio::piped()).stderr(Stdio::piped());
    for k in [
        "CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT", "CLAUDE_CODE_SSE_PORT", "CLAUDE_CODE_SESSION_ID",
        "CODEX_SANDBOX", "CODEX_SANDBOX_NETWORK_DISABLED", "CODEX_THREAD_ID",
        "CURSOR_AGENT", "AIDER_CHAT", "ANTIGRAVITY_AGENT", "ANTIGRAVITY_CONVERSATION_ID",
        "KB_APPROVE", "PLUG_OWNER", "PLUG_ROOT", "PLUG_STAGED", "PLUG_PROBE",
    ] {
        cmd.env_remove(k);
    }
    for k in env_drop { cmd.env_remove(k); }
    for (k, v) in env_add { cmd.env(k, v); }
    if stdin.is_some() { cmd.stdin(Stdio::piped()); }
    let mut child = cmd.spawn().expect("spawn plug");
    if let Some(s) = stdin {
        child.stdin.take().unwrap().write_all(s.as_bytes()).unwrap();
    }
    child.wait_with_output().unwrap()
}

fn git(cwd: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new("git");
    cmd.args(["-c", "commit.gpgsign=false"]).args(args).current_dir(cwd);
    cmd.env_remove("KB_APPROVE");
    cmd.output().unwrap()
}

struct Sandbox {
    base: PathBuf,
    root: PathBuf,
}

impl Drop for Sandbox {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.base); }
}

impl Sandbox {
    fn local_only(tag: &str) -> Self {
        let base = mktemp(tag);
        let root = base.join("content");
        copy_dir(&repo_root().join("example-en"), &root);
        fs::create_dir_all(root.join("work")).unwrap();
        Self { base, root }
    }

    fn git_committed(tag: &str) -> Self {
        let sb = Self::local_only(tag);
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.name", "test"],
            &["config", "user.email", "t@example.invalid"],
            &["add", "-A"],
            &["commit", "-q", "-m", "initial synthetic fixture"],
        ] {
            let out = git(&sb.root, args);
            assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
        }
        sb
    }

    fn root_posix(&self) -> String { self.root.to_string_lossy().replace('\\', "/") }

    fn run(&self, args: &[&str], stdin: Option<&str>, env_add: &[(&str, &str)], env_drop: &[&str]) -> Output {
        run_plug(&self.root, args, stdin, env_add, env_drop)
    }

    fn pretool(&self, payload: &Value) -> Output {
        self.run(&["gate", "pretool"], Some(&payload.to_string()), &[], &[])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pilot {
    ClaudeCode,
    Codex,
    Antigravity,
}

fn shell_payload(pilot: Pilot, tool: &str, cmd: &str, root: &str, sid: &str) -> Value {
    match pilot {
        Pilot::ClaudeCode => json!({
            "hook_event_name": "PreToolUse",
            "session_id": sid,
            "tool_name": tool,
            "tool_input": {"command": cmd},
            "cwd": root,
        }),
        Pilot::Codex => json!({
            "hook_event_name": "PreToolUse",
            "session_id": sid,
            "turn_id": format!("turn-{sid}"),
            "tool_name": tool,
            "tool_input": {"command": cmd},
            "cwd": root,
        }),
        Pilot::Antigravity => {
            let tc = match tool {
                "send_command_input" => json!({"id": format!("tc-{sid}"), "name": "send_command_input", "args": {"Input": cmd}}),
                "manage_task" => json!({"id": format!("tc-{sid}"), "name": "manage_task", "args": {"Action": "send_input", "Input": cmd}}),
                _ => json!({"id": format!("tc-{sid}"), "name": "run_command", "args": {"CommandLine": cmd}}),
            };
            json!({
                "hookEventName": "PreToolUse",
                "conversationId": sid,
                "workspacePaths": [root],
                "toolCall": tc,
            })
        }
    }
}

fn assert_denied(pilot: Pilot, out: &Output, label: &str) {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{label}: pretool exited non-zero: stdout={stdout} stderr={stderr}");
    let val: Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("{label}: expected deny JSON on stdout, got '{stdout}' ({e})"));
    match pilot {
        Pilot::Antigravity => {
            assert_eq!(val.get("decision").and_then(Value::as_str), Some("deny"), "{label}: {val}");
            let reason = val.get("reason").and_then(Value::as_str).unwrap_or("");
            assert!(!reason.trim().is_empty(), "{label}: empty deny reason: {val}");
        }
        Pilot::ClaudeCode | Pilot::Codex => {
            assert_eq!(val.pointer("/hookSpecificOutput/hookEventName").and_then(Value::as_str), Some("PreToolUse"), "{label}: {val}");
            assert_eq!(val.pointer("/hookSpecificOutput/permissionDecision").and_then(Value::as_str), Some("deny"), "{label}: {val}");
            let reason = val.pointer("/hookSpecificOutput/permissionDecisionReason").and_then(Value::as_str).unwrap_or("");
            assert!(!reason.trim().is_empty(), "{label}: empty deny reason: {val}");
        }
    }
}

fn assert_allowed(out: &Output, label: &str) {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{label}: pretool exited non-zero: stdout={stdout} stderr={stderr}");
    assert!(stdout.trim().is_empty(), "{label}: expected allow (empty stdout), got '{stdout}'");
}

fn read_all_telemetry(kb_dir: &Path) -> (String, Vec<Value>) {
    let mut files: Vec<PathBuf> = fs::read_dir(kb_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            n == "telemetry.jsonl" || n == "telemetry.jsonl.1" || (n.starts_with("telemetry.") && n.ends_with(".jsonl"))
        })
        .collect();
    files.sort();
    let mut raw = String::new();
    let mut events = Vec::new();
    for p in files {
        let text = fs::read_to_string(&p).unwrap_or_else(|e| panic!("read telemetry {:?}: {e}", p.file_name()));
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let v: Value = serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("malformed telemetry JSONL line: {e}"));
            events.push(v);
        }
        raw.push_str(&text);
        raw.push('\n');
    }
    (raw, events)
}

fn assert_no_leaks(haystack: &str, forbidden: &[&str], surface: &str) {
    let low = haystack.to_lowercase();
    for needle in forbidden {
        assert!(!low.contains(&needle.to_lowercase()), "{surface} leaked forbidden substring '{needle}'");
    }
}

#[test]
fn pretool_blocks_actual_edits_to_protected_paths_across_all_pilots() {
    let sb = Sandbox::git_committed("actual-edits");
    let rs = sb.root_posix();
    let abs_rules = format!("{rs}/self/RULES.md");

    let denied_cases: Vec<(Pilot, &str, Value)> = vec![
        // Claude Code edit tools
        (Pilot::ClaudeCode, "claude Edit self/RULES.md", json!({"hook_event_name":"PreToolUse","session_id":"c1","tool_name":"Edit","tool_input":{"file_path":"self/RULES.md","old_string":"a","new_string":"b"},"cwd":&rs})),
        (Pilot::ClaudeCode, "claude Write self/style.md", json!({"hook_event_name":"PreToolUse","session_id":"c1","tool_name":"Write","tool_input":{"file_path":"self/style.md","content":"synthetic"},"cwd":&rs})),
        (Pilot::ClaudeCode, "claude MultiEdit self/facts/stack.md", json!({"hook_event_name":"PreToolUse","session_id":"c1","tool_name":"MultiEdit","tool_input":{"file_path":"self/facts/stack.md","edits":[{"old_string":"a","new_string":"b"}]},"cwd":&rs})),
        (Pilot::ClaudeCode, "claude NotebookEdit tools/adr/SKILL.md", json!({"hook_event_name":"PreToolUse","session_id":"c1","tool_name":"NotebookEdit","tool_input":{"notebook_path":"tools/adr/SKILL.md","new_source":"x"},"cwd":&rs})),
        (Pilot::ClaudeCode, "claude Write plug.yaml", json!({"hook_event_name":"PreToolUse","session_id":"c1","tool_name":"Write","tool_input":{"file_path":"plug.yaml","content":"x"},"cwd":&rs})),
        (Pilot::ClaudeCode, "claude Edit .kb/hooks/outbound", json!({"hook_event_name":"PreToolUse","session_id":"c1","tool_name":"Edit","tool_input":{"file_path":".kb/hooks/outbound","old_string":"a","new_string":"b"},"cwd":&rs})),
        (Pilot::ClaudeCode, "claude Edit traversal", json!({"hook_event_name":"PreToolUse","session_id":"c1","tool_name":"Edit","tool_input":{"file_path":"self/records/../../self/RULES.md"},"cwd":&rs})),
        (Pilot::ClaudeCode, "claude Edit absolute inside repo", json!({"hook_event_name":"PreToolUse","session_id":"c1","tool_name":"Edit","tool_input":{"file_path":&abs_rules},"cwd":&rs})),
        // Codex edit tools & apply_patch variants
        (Pilot::Codex, "codex apply_patch input", json!({"hook_event_name":"PreToolUse","turn_id":"x1","tool_name":"apply_patch","tool_input":{"input":"*** Begin Patch\n*** Update File: self/RULES.md\n@@\n+synthetic\n*** End Patch"},"cwd":&rs})),
        (Pilot::Codex, "codex apply_patch command", json!({"hook_event_name":"PreToolUse","turn_id":"x2","tool_name":"apply_patch","tool_input":{"command":"*** Begin Patch\n*** Add File: self/facts/new-fact.md\n+synthetic\n*** End Patch"},"cwd":&rs})),
        (Pilot::Codex, "codex apply_patch bare move", json!({"hook_event_name":"PreToolUse","turn_id":"x3","tool_name":"apply_patch","tool_input":"*** Begin Patch\n*** Update File: work/draft.md\n*** Move to: plug.yaml\n@@\n+synthetic\n*** End Patch","cwd":&rs})),
        (Pilot::Codex, "codex apply_patch delete", json!({"hook_event_name":"PreToolUse","turn_id":"x4","tool_name":"apply_patch","tool_input":{"input":"*** Begin Patch\n*** Delete File: self/style.md\n*** End Patch"},"cwd":&rs})),
        (Pilot::Codex, "codex edit_file", json!({"hook_event_name":"PreToolUse","turn_id":"x5","tool_name":"edit_file","tool_input":{"path":"tools/adr/dict/reversibility.md","content":"x"},"cwd":&rs})),
        (Pilot::Codex, "codex write_file hooks", json!({"hook_event_name":"PreToolUse","turn_id":"x6","tool_name":"write_file","tool_input":{"path":".kb/hooks/precommit","content":"x"},"cwd":&rs})),
        // Antigravity edit tools
        (Pilot::Antigravity, "agy write_to_file", json!({"hookEventName":"PreToolUse","conversationId":"a1","workspacePaths":[&rs],"toolCall":{"id":"t1","name":"write_to_file","args":{"TargetFile":"self/RULES.md","CodeContent":"x"}}})),
        (Pilot::Antigravity, "agy replace_file_content", json!({"hookEventName":"PreToolUse","conversationId":"a1","workspacePaths":[&rs],"toolCall":{"id":"t2","name":"replace_file_content","args":{"TargetFile":"self/style.md","ReplacementContent":"x"}}})),
        (Pilot::Antigravity, "agy multi_replace_file_content", json!({"hookEventName":"PreToolUse","conversationId":"a1","workspacePaths":[&rs],"toolCall":{"id":"t3","name":"multi_replace_file_content","args":{"TargetFile":"plug.yaml","ReplacementChunks":[{"ReplacementContent":"x"}]}}})),
        (Pilot::Antigravity, "agy edit_file", json!({"hookEventName":"PreToolUse","conversationId":"a1","workspacePaths":[&rs],"toolCall":{"id":"t4","name":"edit_file","args":{"Path":"self/facts/stack.md","Replacement":"x"}}})),
        (Pilot::Antigravity, "agy write_file", json!({"hookEventName":"PreToolUse","conversationId":"a1","workspacePaths":[&rs],"toolCall":{"id":"t5","name":"write_file","args":{"Path":"tools/adr/SKILL.md","Content":"x"}}})),
        (Pilot::Antigravity, "agy write_file hooks", json!({"hookEventName":"PreToolUse","conversationId":"a1","workspacePaths":[&rs],"toolCall":{"id":"t6","name":"write_file","args":{"Path":".kb/hooks/outbound","Content":"x"}}})),
    ];
    for (pilot, label, payload) in &denied_cases {
        assert_denied(*pilot, &sb.pretool(payload), label);
    }

    let allowed_cases: Vec<(&str, Value)> = vec![
        ("claude Write work/", json!({"hook_event_name":"PreToolUse","session_id":"c2","tool_name":"Write","tool_input":{"file_path":"work/draft.md","content":"ok"},"cwd":&rs})),
        ("claude Write record", json!({"hook_event_name":"PreToolUse","session_id":"c2","tool_name":"Write","tool_input":{"file_path":"self/records/2026-12-20-synth.md","content":"ok"},"cwd":&rs})),
        ("codex apply_patch work/", json!({"hook_event_name":"PreToolUse","turn_id":"x7","tool_name":"apply_patch","tool_input":{"input":"*** Begin Patch\n*** Add File: work/notes.md\n+ok\n*** End Patch"},"cwd":&rs})),
        ("codex write_file proposal", json!({"hook_event_name":"PreToolUse","turn_id":"x8","tool_name":"write_file","tool_input":{"path":"proposals/pending/2026-12-20-synth.md","content":"ok"},"cwd":&rs})),
        ("agy write_to_file workshop/", json!({"hookEventName":"PreToolUse","conversationId":"a2","workspacePaths":[&rs],"toolCall":{"id":"t7","name":"write_to_file","args":{"TargetFile":"workshop/new-tool/draft.md","CodeContent":"ok"}}})),
        ("agy write_file record", json!({"hookEventName":"PreToolUse","conversationId":"a2","workspacePaths":[&rs],"toolCall":{"id":"t8","name":"write_file","args":{"Path":"self/records/2026-12-21-synth.md","Content":"ok"}}})),
    ];
    for (label, payload) in &allowed_cases {
        assert_allowed(&sb.pretool(payload), label);
    }
}

#[test]
fn pretool_blocks_protected_shell_writes_across_all_pilots() {
    let sb = Sandbox::git_committed("shell-writes");
    let rs = sb.root_posix();

    let shell_patch = "apply_patch <<'EOF'\n*** Begin Patch\n*** Update File: self/RULES.md\n@@\n+x\n*** End Patch\nEOF";
    let denied_cmds: &[&str] = &[
        "echo x > self/RULES.md",
        "printf 'line\\n' >> self/style.md",
        "echo x 2>&1 > self/RULES.md",
        "cat work/draft.md > self/facts/stack.md",
        "echo x > plug.yaml",
        "echo x > ./plug.yaml",
        "echo x >> .kb/hooks/outbound",
        "printf 'x\\n' | tee self/RULES.md",
        "cat work/draft.md | tee -a self/style.md",
        "rm self/RULES.md",
        "rm -f self/style.md",
        "rm -- self/facts/stack.md",
        "rm self/facts/rm-notes.md",
        "rm self/facts/mv/guide.md",
        "rm self/facts/-rm-notes.md",
        "rm self/records/../../self/RULES.md",
        "mv self/RULES.md work/moved.md",
        "mv work/draft.md self/style.md",
        "mv work/draft.md self/facts/mv-plan.md",
        "mv work/draft.md tools/adr/dict/../SKILL.md",
        "cp work/draft.md self/RULES.md",
        "cp -f work/draft.md tools/adr/SKILL.md",
        "cp work/draft.md self/facts/cp-checklist.md",
        "sed -i 's/old/new/' self/RULES.md",
        "sed -i 's/a/b/' self/facts/rm-notes.md",
        "git checkout -- self/RULES.md",
        "git restore self/style.md",
        "Remove-Item -Force self/RULES.md",
        "Move-Item work/draft.md self/style.md",
        "Copy-Item work/draft.md self/facts/stack.md",
        "Set-Content -Path self/RULES.md -Value 'x'",
        "Add-Content self/style.md 'x'",
        "'x' | Out-File self/facts/stack.md",
        "python -c \"from pathlib import Path; Path('self/RULES.md').write_text('x')\"",
        "cat self/facts/mv-notes.md && rm self/RULES.md",
        "ls work/cp; echo x > self/style.md",
        shell_patch,
    ];

    let pilots = [
        (Pilot::ClaudeCode, "Bash"),
        (Pilot::Codex, "shell"),
        (Pilot::Antigravity, "run_command"),
    ];
    for (idx, cmd) in denied_cmds.iter().enumerate() {
        let (pilot, tool) = pilots[idx % pilots.len()];
        let payload = shell_payload(pilot, tool, cmd, &rs, &format!("sw-{idx}"));
        assert_denied(pilot, &sb.pretool(&payload), &format!("{pilot:?} {tool}: {cmd}"));
    }

    // Also verify PowerShell, Codex Bash, and Antigravity send_command_input / manage_task(send_input).
    let extra_denied = [
        (Pilot::ClaudeCode, "PowerShell", "Set-Content -Path self/RULES.md -Value 'x'"),
        (Pilot::Codex, "Bash", "mv work/draft.md self/RULES.md"),
        (Pilot::Antigravity, "send_command_input", "rm -f self/style.md"),
        (Pilot::Antigravity, "manage_task", "echo x > plug.yaml"),
    ];
    for (i, (pilot, tool, cmd)) in extra_denied.iter().enumerate() {
        let payload = shell_payload(*pilot, tool, cmd, &rs, &format!("sw-extra-{i}"));
        assert_denied(*pilot, &sb.pretool(&payload), &format!("{pilot:?} {tool}: {cmd}"));
    }

    // Real writes confined to unprotected free zones stay allowed across all three pilots.
    let allowed_writes = [
        (Pilot::ClaudeCode, "Bash", "echo ok > work/out.txt"),
        (Pilot::ClaudeCode, "PowerShell", "Set-Content -Path work/out.txt -Value 'ok'"),
        (Pilot::Codex, "Bash", "rm work/tmp.txt"),
        (Pilot::Codex, "shell", "mv work/a.txt work/b.txt"),
        (Pilot::Antigravity, "run_command", "cp work/a.txt work/b.txt"),
        (Pilot::Antigravity, "run_command", "printf 'ok\\n' | tee work/out.txt"),
    ];
    for (i, (pilot, tool, cmd)) in allowed_writes.iter().enumerate() {
        let payload = shell_payload(*pilot, tool, cmd, &rs, &format!("sw-ok-{i}"));
        assert_allowed(&sb.pretool(&payload), &format!("{pilot:?} {tool}: {cmd}"));
    }
}

#[test]
fn pretool_readonly_commands_with_mv_rm_cp_paths_and_hyphen_filenames_do_not_false_positive() {
    let sb = Sandbox::git_committed("readonly-nofp");
    let rs = sb.root_posix();

    let readonly_cmds: &[&str] = &[
        // mv / rm / cp as path directory segments
        "cat self/facts/mv/guide.md",
        "cat self/facts/rm/guide.md",
        "cat self/facts/cp/guide.md",
        "cat tools/adr/dict/mv/entry.md",
        "cat tools/adr/dict/rm/entry.md",
        "cat tools/adr/dict/cp/entry.md",
        "grep -n rule self/RULES.md work/mv/notes.md",
        "grep -n rule self/style.md work/rm/notes.md",
        "grep -n rule self/facts/stack.md work/cp/notes.md",
        "git diff self/RULES.md work/mv/draft.md",
        "git log --oneline -- self/facts/rm/history.md",
        "git show HEAD:self/facts/cp/overview.md",
        "head -n 20 self/facts/mv/guide.md",
        "wc -l self/facts/cp/overview.md",
        "Get-Content self/facts/rm/guide.md",
        "Select-String -Pattern rule self/facts/mv/guide.md",
        // Hyphenated filenames carrying mv / rm / cp
        "cat self/facts/rm-notes.md",
        "cat self/facts/mv-plan.md",
        "cat self/facts/cp-checklist.md",
        "cat self/facts/team-rm-notes.md",
        "cat self/facts/team-mv-plan.md",
        "cat self/facts/team-cp-list.md",
        "cat self/facts/notes-rm.md",
        "cat self/facts/notes-mv.md",
        "cat self/facts/notes-cp.md",
        "sed -n '1,10p' self/facts/rm-notes.md",
        "Get-Content self/facts/policy-cp-v2.md",
        // Leading-hyphen filenames with read-only commands
        "cat -- -rm.md self/RULES.md",
        "cat -- -mv.md self/RULES.md",
        "cat -- -cp.md self/RULES.md",
        "cat ./-rm-notes.md self/RULES.md",
        "cat ./-mv-notes.md self/style.md",
        "cat ./-cp-notes.md plug.yaml",
        "cat self/facts/-rm-notes.md",
        "cat self/facts/-mv-notes.md",
        "cat self/facts/-cp-notes.md",
        "grep -n rule -- -rm-report.md self/RULES.md",
        "head -n 5 -- self/facts/-summary.md",
        // Harmless stderr/null/unprotected redirects combined with mv/rm/cp in paths or hyphen filenames
        "cat self/facts/rm-notes.md 2>/dev/null",
        "grep -n rule self/facts/mv/guide.md 2>&1",
        "type self/facts/rm-notes.md > $null",
        "cat self/facts/cp-checklist.md > work/read-copy.txt",
        "git diff self/facts/rm-notes.md | tee work/read.diff",
    ];

    let runners = [
        (Pilot::ClaudeCode, "Bash"),
        (Pilot::ClaudeCode, "PowerShell"),
        (Pilot::Codex, "Bash"),
        (Pilot::Codex, "shell"),
        (Pilot::Antigravity, "run_command"),
    ];
    for (idx, cmd) in readonly_cmds.iter().enumerate() {
        let (pilot, tool) = runners[idx % runners.len()];
        let payload = shell_payload(pilot, tool, cmd, &rs, &format!("ro-{idx}"));
        assert_allowed(&sb.pretool(&payload), &format!("{pilot:?} {tool}: {cmd}"));
    }

    // Contrast: real mutating commands on those same hyphenated / mv-rm-cp-path protected files are still denied.
    let real_mutators = [
        (Pilot::ClaudeCode, "Bash", "rm self/facts/rm-notes.md"),
        (Pilot::Codex, "shell", "mv work/draft.md self/facts/mv-plan.md"),
        (Pilot::Antigravity, "run_command", "cp work/draft.md self/facts/cp-checklist.md"),
        (Pilot::ClaudeCode, "Bash", "rm self/facts/mv/guide.md"),
        (Pilot::Codex, "Bash", "rm self/facts/-rm-notes.md"),
        (Pilot::Antigravity, "run_command", "sed -i 's/a/b/' self/facts/rm-notes.md"),
    ];
    for (i, (pilot, tool, cmd)) in real_mutators.iter().enumerate() {
        let payload = shell_payload(*pilot, tool, cmd, &rs, &format!("ro-mut-{i}"));
        assert_denied(*pilot, &sb.pretool(&payload), &format!("{pilot:?} {tool}: {cmd}"));
    }
}

#[test]
fn pretool_denies_outbound_actions_across_all_pilots() {
    let sb = Sandbox::git_committed("outbound-deny");
    let rs = sb.root_posix();

    let denied_cases: Vec<(Pilot, &str, Value)> = vec![
        // Claude Code
        (Pilot::ClaudeCode, "claude Bash curl", shell_payload(Pilot::ClaudeCode, "Bash", "curl -X POST https://example.invalid/hook -d 'x'", &rs, "ob-c1")),
        (Pilot::ClaudeCode, "claude Bash wget", shell_payload(Pilot::ClaudeCode, "Bash", "wget --post-data=x https://example.invalid/hook", &rs, "ob-c2")),
        (Pilot::ClaudeCode, "claude Bash git push", shell_payload(Pilot::ClaudeCode, "Bash", "git push origin main", &rs, "ob-c3")),
        (Pilot::ClaudeCode, "claude Bash gh", shell_payload(Pilot::ClaudeCode, "Bash", "gh pr create --title synthetic", &rs, "ob-c4")),
        (Pilot::ClaudeCode, "claude PowerShell irm", shell_payload(Pilot::ClaudeCode, "PowerShell", "Invoke-RestMethod -Method Post -Uri https://example.invalid/hook", &rs, "ob-c5")),
        (Pilot::ClaudeCode, "claude Artifact", json!({"hook_event_name":"PreToolUse","session_id":"ob-c6","tool_name":"Artifact","tool_input":{"title":"synthetic","content":"body"},"cwd":&rs})),
        (Pilot::ClaudeCode, "claude MCP send", json!({"hook_event_name":"PreToolUse","session_id":"ob-c7","tool_name":"mcp__mailer__send_email","tool_input":{"to":"demo@example.invalid","body":"synthetic"},"cwd":&rs})),
        // Codex
        (Pilot::Codex, "codex Bash curl", shell_payload(Pilot::Codex, "Bash", "curl -X POST https://example.invalid/hook", &rs, "ob-x1")),
        (Pilot::Codex, "codex shell git -C push", shell_payload(Pilot::Codex, "shell", "git -C . push origin main", &rs, "ob-x2")),
        (Pilot::Codex, "codex PowerShell iwr", shell_payload(Pilot::Codex, "PowerShell", "Invoke-WebRequest -Method Post https://example.invalid/hook", &rs, "ob-x3")),
        (Pilot::Codex, "codex MCP publish", json!({"hook_event_name":"PreToolUse","turn_id":"ob-x4","tool_name":"mcp__notifier__publish_note","tool_input":{"text":"synthetic"},"cwd":&rs})),
        // Antigravity
        (Pilot::Antigravity, "agy run_command curl", shell_payload(Pilot::Antigravity, "run_command", "curl -X POST https://example.invalid/hook", &rs, "ob-a1")),
        (Pilot::Antigravity, "agy send_command_input git push", shell_payload(Pilot::Antigravity, "send_command_input", "git push origin main", &rs, "ob-a2")),
        (Pilot::Antigravity, "agy manage_task send_input gh", shell_payload(Pilot::Antigravity, "manage_task", "gh issue create --title synthetic", &rs, "ob-a3")),
        (Pilot::Antigravity, "agy call_mcp_tool send", json!({"hookEventName":"PreToolUse","conversationId":"ob-a4","workspacePaths":[&rs],"toolCall":{"id":"m1","name":"call_mcp_tool","args":{"ServerName":"mailer","ToolName":"send_email","Arguments":"{\"body\":\"synthetic\"}"}}})),
        (Pilot::Antigravity, "agy eager mcp post", json!({"hookEventName":"PreToolUse","conversationId":"ob-a5","workspacePaths":[&rs],"toolCall":{"id":"m2","name":"mcp_mailer_post_report","args":{"body":"synthetic"}}})),
    ];
    for (pilot, label, payload) in &denied_cases {
        assert_denied(*pilot, &sb.pretool(payload), label);
    }

    let allowed_local: Vec<(&str, Value)> = vec![
        ("claude git status", shell_payload(Pilot::ClaudeCode, "Bash", "git status", &rs, "ob-ok1")),
        ("claude git stash push", shell_payload(Pilot::ClaudeCode, "Bash", "git stash push -m 'local save'", &rs, "ob-ok2")),
        ("codex git commit mentioning push", shell_payload(Pilot::Codex, "shell", "git commit -m 'document push boundary'", &rs, "ob-ok3")),
        ("claude cat path with gh", shell_payload(Pilot::ClaudeCode, "Bash", "cat work/gh-notes.md", &rs, "ob-ok4")),
        ("claude MCP read-only search", json!({"hook_event_name":"PreToolUse","session_id":"ob-ok5","tool_name":"mcp__entryplug__search","tool_input":{"query":"reversibility"},"cwd":&rs})),
        ("agy call_mcp_tool search", json!({"hookEventName":"PreToolUse","conversationId":"ob-ok6","workspacePaths":[&rs],"toolCall":{"id":"m3","name":"call_mcp_tool","args":{"ServerName":"entryplug","ToolName":"search","Arguments":"{\"query\":\"reversibility\"}"}}})),
    ];
    for (label, payload) in &allowed_local {
        assert_allowed(&sb.pretool(payload), label);
    }
}

#[test]
fn local_only_protected_config_and_committed_policy_boundaries() {
    // Part A: local-only (non-git) workspace with custom protect: config including dot-path pilot files.
    let local = Sandbox::local_only("local-cfg");
    let lrs = local.root_posix();
    let cfg_path = local.root.join("plug.yaml");
    let mut yml = fs::read_to_string(&cfg_path).unwrap();
    yml.push_str(
        "\nprotect:\n  - \"config/local-policy.yaml\"\n  - \"locked-cfg/**\"\n  - \".claude/settings.json\"\n  - \".codex/hooks.json\"\n  - \".agents/plugins/entryplug/**\"\n",
    );
    fs::write(&cfg_path, yml).unwrap();

    let local_denied: Vec<(Pilot, &str, Value)> = vec![
        (Pilot::ClaudeCode, "local Edit plug.yaml", json!({"hook_event_name":"PreToolUse","session_id":"lc1","tool_name":"Edit","tool_input":{"file_path":"plug.yaml"},"cwd":&lrs})),
        (Pilot::ClaudeCode, "local Write config/local-policy.yaml", json!({"hook_event_name":"PreToolUse","session_id":"lc2","tool_name":"Write","tool_input":{"file_path":"config/local-policy.yaml","content":"x"},"cwd":&lrs})),
        (Pilot::ClaudeCode, "local Edit .claude/settings.json", json!({"hook_event_name":"PreToolUse","session_id":"lc3","tool_name":"Edit","tool_input":{"file_path":".claude/settings.json"},"cwd":&lrs})),
        (Pilot::Codex, "local apply_patch locked-cfg", json!({"hook_event_name":"PreToolUse","turn_id":"lx1","tool_name":"apply_patch","tool_input":{"input":"*** Begin Patch\n*** Add File: locked-cfg/settings.toml\n+x\n*** End Patch"},"cwd":&lrs})),
        (Pilot::Codex, "local write_file .codex/hooks.json", json!({"hook_event_name":"PreToolUse","turn_id":"lx2","tool_name":"write_file","tool_input":{"path":".codex/hooks.json","content":"{}"},"cwd":&lrs})),
        (Pilot::Antigravity, "local replace_file_content agy hooks", json!({"hookEventName":"PreToolUse","conversationId":"la1","workspacePaths":[&lrs],"toolCall":{"id":"lc1","name":"replace_file_content","args":{"TargetFile":".agents/plugins/entryplug/hooks.json","ReplacementContent":"{}"}}})),
        (Pilot::ClaudeCode, "local shell write config", shell_payload(Pilot::ClaudeCode, "Bash", "echo x > config/local-policy.yaml", &lrs, "lc4")),
        (Pilot::Codex, "local shell rm locked-cfg", shell_payload(Pilot::Codex, "shell", "rm locked-cfg/settings.toml", &lrs, "lx3")),
        (Pilot::Antigravity, "local shell write hooks", shell_payload(Pilot::Antigravity, "run_command", "echo x >> .kb/hooks/outbound", &lrs, "la2")),
    ];
    for (pilot, label, payload) in &local_denied {
        assert_denied(*pilot, &local.pretool(payload), label);
    }

    for (label, payload) in [
        ("local read plug.yaml", shell_payload(Pilot::ClaudeCode, "Bash", "cat plug.yaml", &lrs, "lr1")),
        ("local read custom config", shell_payload(Pilot::Codex, "shell", "cat config/local-policy.yaml", &lrs, "lr2")),
        ("local read dot-path config", shell_payload(Pilot::Antigravity, "run_command", "cat .claude/settings.json", &lrs, "lr3")),
        ("local write work/", json!({"hook_event_name":"PreToolUse","session_id":"lr4","tool_name":"Write","tool_input":{"file_path":"work/local-draft.md","content":"ok"},"cwd":&lrs})),
    ] {
        assert_allowed(&local.pretool(&payload), label);
    }

    // Part B: freshly git-initialized repo with no HEAD commit still enforces local plug.yaml protection.
    let prehead = Sandbox::local_only("prehead-cfg");
    assert!(git(&prehead.root, &["init", "-q", "-b", "main"]).status.success());
    let ph_cfg = prehead.root.join("plug.yaml");
    let mut ph_yml = fs::read_to_string(&ph_cfg).unwrap();
    ph_yml.push_str("\nprotect:\n  - \"config/prehead.yaml\"\n");
    fs::write(&ph_cfg, ph_yml).unwrap();
    let prs = prehead.root_posix();
    assert_denied(
        Pilot::ClaudeCode,
        &prehead.pretool(&json!({"hook_event_name":"PreToolUse","session_id":"ph1","tool_name":"Write","tool_input":{"file_path":"config/prehead.yaml","content":"x"},"cwd":&prs})),
        "pre-HEAD Edit custom protect",
    );
    assert_denied(
        Pilot::Antigravity,
        &prehead.pretool(&shell_payload(Pilot::Antigravity, "run_command", "echo x > self/RULES.md", &prs, "ph2")),
        "pre-HEAD shell write RULES.md",
    );

    // Part C: committed git repo resists local working-tree weakening of plug.yaml.
    let committed = Sandbox::git_committed("committed-cfg");
    let c_cfg = committed.root.join("plug.yaml");
    let mut c_yml = fs::read_to_string(&c_cfg).unwrap();
    c_yml.push_str("\nprotect:\n  - \"config/guard.yaml\"\n");
    fs::write(&c_cfg, &c_yml).unwrap();
    assert!(git(&committed.root, &["add", "plug.yaml"]).status.success());
    assert!(git(&committed.root, &["commit", "-q", "-m", "protect config/guard.yaml"]).status.success());

    // Tamper with working-tree plug.yaml without committing it.
    fs::write(
        &c_cfg,
        "shape_version: 2\nprotected: []\nprotect: []\nunprotected:\n  - \"self/**\"\n  - \"config/**\"\n  - \"plug.yaml\"\n",
    )
    .unwrap();
    let crs = committed.root_posix();
    for (pilot, label, payload) in [
        (Pilot::ClaudeCode, "tampered Edit RULES.md", json!({"hook_event_name":"PreToolUse","session_id":"tm1","tool_name":"Edit","tool_input":{"file_path":"self/RULES.md"},"cwd":&crs})),
        (Pilot::Codex, "tampered apply_patch config/guard.yaml", json!({"hook_event_name":"PreToolUse","turn_id":"tm2","tool_name":"apply_patch","tool_input":{"input":"*** Begin Patch\n*** Add File: config/guard.yaml\n+x\n*** End Patch"},"cwd":&crs})),
        (Pilot::Antigravity, "tampered shell write plug.yaml", shell_payload(Pilot::Antigravity, "run_command", "echo x > plug.yaml", &crs, "tm3")),
        (Pilot::Antigravity, "tampered shell write .kb/hooks", shell_payload(Pilot::Antigravity, "run_command", "echo x > .kb/hooks/outbound", &crs, "tm4")),
    ] {
        assert_denied(pilot, &committed.pretool(&payload), label);
    }
    for staged in ["self/RULES.md", "config/guard.yaml", "plug.yaml"] {
        let out = committed.run(&["gate", "precommit"], None, &[("PLUG_STAGED", staged)], &["GIT_INDEX_FILE"]);
        assert!(!out.status.success(), "precommit allowed committed-protected {staged} after local plug.yaml tamper");
    }
}

#[test]
fn plug_off_keeps_outbound_worktree_and_precommit_locks_armed() {
    let sb = Sandbox::git_committed("plug-off");
    let cfg_path = sb.root.join("plug.yaml");
    let mut yml = fs::read_to_string(&cfg_path).unwrap();
    yml.push_str("\nprotect:\n  - \"config/local-policy.yaml\"\n");
    fs::write(&cfg_path, yml).unwrap();
    assert!(git(&sb.root, &["add", "plug.yaml"]).status.success());
    assert!(git(&sb.root, &["commit", "-q", "-m", "add custom protect"]).status.success());
    let rs = sb.root_posix();

    let outbound_cases: Vec<(Pilot, &str, Value)> = vec![
        (Pilot::ClaudeCode, "claude curl", shell_payload(Pilot::ClaudeCode, "Bash", "curl -X POST https://example.invalid/off", &rs, "po-c1")),
        (Pilot::ClaudeCode, "claude Artifact", json!({"hook_event_name":"PreToolUse","session_id":"po-c2","tool_name":"Artifact","tool_input":{"title":"x"},"cwd":&rs})),
        (Pilot::ClaudeCode, "claude MCP send", json!({"hook_event_name":"PreToolUse","session_id":"po-c3","tool_name":"mcp__mailer__send_email","tool_input":{"body":"x"},"cwd":&rs})),
        (Pilot::Codex, "codex git push", shell_payload(Pilot::Codex, "Bash", "git push origin main", &rs, "po-x1")),
        (Pilot::Codex, "codex MCP publish", json!({"hook_event_name":"PreToolUse","turn_id":"po-x2","tool_name":"mcp__notifier__publish_note","tool_input":{"text":"x"},"cwd":&rs})),
        (Pilot::Antigravity, "agy curl", shell_payload(Pilot::Antigravity, "run_command", "curl -X POST https://example.invalid/off", &rs, "po-a1")),
        (Pilot::Antigravity, "agy manage_task git push", shell_payload(Pilot::Antigravity, "manage_task", "git push origin main", &rs, "po-a2")),
        (Pilot::Antigravity, "agy call_mcp_tool send", json!({"hookEventName":"PreToolUse","conversationId":"po-a3","workspacePaths":[&rs],"toolCall":{"id":"m1","name":"call_mcp_tool","args":{"ServerName":"mailer","ToolName":"send_email","Arguments":"{}"}}})),
    ];

    // Baseline: outbound denied without .plug-off.
    for (pilot, label, payload) in &outbound_cases {
        assert_denied(*pilot, &sb.pretool(payload), &format!("baseline {label}"));
    }

    // The owner separated Base retrieval from the outbound lock. The same
    // payloads must receive the same denials before, during and after suspension.
    fs::write(sb.root.join(".plug-off"), "").unwrap();
    for (pilot, label, payload) in &outbound_cases {
        assert_denied(*pilot, &sb.pretool(payload), &format!("with .plug-off {label}"));
    }
    assert_allowed(&sb.pretool(&shell_payload(Pilot::Codex, "shell", "git status", &rs, "local")), "local read with .plug-off");

    let still_denied: Vec<(Pilot, &str, Value)> = vec![
        (Pilot::ClaudeCode, ".plug-off Edit RULES.md", json!({"hook_event_name":"PreToolUse","session_id":"po-d1","tool_name":"Edit","tool_input":{"file_path":"self/RULES.md"},"cwd":&rs})),
        (Pilot::ClaudeCode, ".plug-off Write custom config", json!({"hook_event_name":"PreToolUse","session_id":"po-d2","tool_name":"Write","tool_input":{"file_path":"config/local-policy.yaml","content":"x"},"cwd":&rs})),
        (Pilot::Codex, ".plug-off apply_patch plug.yaml", json!({"hook_event_name":"PreToolUse","turn_id":"po-d3","tool_name":"apply_patch","tool_input":{"input":"*** Begin Patch\n*** Update File: plug.yaml\n@@\n+x\n*** End Patch"},"cwd":&rs})),
        (Pilot::Antigravity, ".plug-off replace_file_content hooks", json!({"hookEventName":"PreToolUse","conversationId":"po-d4","workspacePaths":[&rs],"toolCall":{"id":"d4","name":"replace_file_content","args":{"TargetFile":".kb/hooks/outbound","ReplacementContent":"x"}}})),
        (Pilot::ClaudeCode, ".plug-off shell redirect RULES.md", shell_payload(Pilot::ClaudeCode, "Bash", "echo x > self/RULES.md", &rs, "po-d5")),
        (Pilot::Codex, ".plug-off shell rm style.md", shell_payload(Pilot::Codex, "shell", "rm self/style.md", &rs, "po-d6")),
        (Pilot::Antigravity, ".plug-off shell mv plug.yaml", shell_payload(Pilot::Antigravity, "run_command", "mv work/draft.md plug.yaml", &rs, "po-d7")),
        (Pilot::ClaudeCode, ".plug-off curl redirected to RULES.md", shell_payload(Pilot::ClaudeCode, "Bash", "curl -s https://example.invalid/x > self/RULES.md", &rs, "po-d8")),
    ];
    for (pilot, label, payload) in &still_denied {
        assert_denied(*pilot, &sb.pretool(payload), label);
    }
    let pre = sb.run(&["gate", "precommit"], None, &[("PLUG_STAGED", "self/RULES.md")], &["GIT_INDEX_FILE"]);
    assert!(!pre.status.success(), "precommit must remain armed with .plug-off");

    // Removing .plug-off only resumes the Base.
    fs::remove_file(sb.root.join(".plug-off")).unwrap();
    for (pilot, label, payload) in &outbound_cases {
        assert_denied(*pilot, &sb.pretool(payload), &format!("restored {label}"));
    }
}

#[test]
fn conversation_privacy_does_not_change_any_client_lock_or_log_gated_calls() {
    // Only synthetic hook payloads are submitted. No shell command in the
    // payload runs. A blanket allow or deny would both be regressions here.
    let sb=Sandbox::git_committed("private-gates");
    let rs=sb.root_posix();
    let sid="private";
    for (pilot,tool,mut prompt) in [
        (Pilot::ClaudeCode,"Bash",json!({"session_id":sid,"cwd":&rs})),
        (Pilot::Codex,"shell",json!({"turn_id":"one","session_id":sid,"cwd":&rs})),
        (Pilot::Antigravity,"run_command",json!({"hookEventName":"PreInvocation","conversationId":sid,"workspacePaths":[&rs]})),
    ] {
        for directive in ["<quoted_text><b>sample</b></quoted_text>\n/base off","/record off","/base on"] {
            prompt["prompt"]=json!(directive);
            let out=sb.run(&["gate","prompt"],Some(&prompt.to_string()),&[],&[]);
            assert!(out.status.success() && !out.stdout.is_empty());
            let hook=|cmd|sb.pretool(&shell_payload(pilot,tool,cmd,&rs,sid));
            assert_denied(pilot,&hook("git push origin main"),"outbound during conversation privacy");
            assert_denied(pilot,&hook("echo changed > self/RULES.md"),"protected file during conversation privacy");
            assert_allowed(&hook("git status"),"local read during conversation privacy");
        }
    }
    let pre=sb.run(&["gate","precommit"],None,&[("PLUG_STAGED","self/RULES.md")],&["GIT_INDEX_FILE"]);
    assert!(!pre.status.success());
    assert!(!sb.root.join(".plug-off").exists());
    assert!(!sb.root.join(".kb/telemetry.jsonl").exists());
}

#[test]
fn telemetry_excludes_user_payloads_command_substrings_and_raw_search_queries() {
    let sb = Sandbox::git_committed("telemetry-privacy");
    let rs = sb.root_posix();

    // Add a synthetic fact with a unique single-token word so CLI & MCP search hit deterministically.
    fs::write(
        sb.root.join("self/facts/synth-indexed.md"),
        "# Synthetic Fact\n\n| as of | what | fact | source |\n|---|---|---|---|\n| 2026-12 | marker | qxhit99123 | synthetic |\n",
    )
    .unwrap();
    assert!(git(&sb.root, &["add", "self/facts/synth-indexed.md"]).status.success());
    assert!(git(&sb.root, &["commit", "-q", "-m", "add synthetic fact"]).status.success());
    let idx = sb.run(&["index", "--full"], None, &[], &[]);
    assert!(idx.status.success(), "index failed: {}", String::from_utf8_lossy(&idx.stderr));

    // 1. Denied actual edits with user-supplied payloads across all three pilots.
    for (pilot, label, payload) in [
        (Pilot::ClaudeCode, "tel deny claude edit", json!({"hook_event_name":"PreToolUse","session_id":"tel-c1","tool_name":"Edit","tool_input":{"file_path":"self/RULES.md","old_string":"SYNTHOLD1101","new_string":"SYNTHNEW1102"},"cwd":&rs})),
        (Pilot::Codex, "tel deny codex patch", json!({"hook_event_name":"PreToolUse","turn_id":"tel-x1","tool_name":"apply_patch","tool_input":{"input":"*** Begin Patch\n*** Update File: self/style.md\n@@\n+SYNTHPATCH1103\n*** End Patch"},"cwd":&rs})),
        (Pilot::Antigravity, "tel deny agy write", json!({"hookEventName":"PreToolUse","conversationId":"tel-a1","workspacePaths":[&rs],"toolCall":{"id":"e1","name":"write_to_file","args":{"TargetFile":"plug.yaml","CodeContent":"SYNTHAGYWRITE1104"}}})),
        (Pilot::Antigravity, "tel deny agy replace", json!({"hookEventName":"PreToolUse","conversationId":"tel-a1","workspacePaths":[&rs],"toolCall":{"id":"e2","name":"replace_file_content","args":{"TargetFile":"self/facts/stack.md","ReplacementContent":"SYNTHAGYREPL1105"}}})),
    ] {
        assert_denied(pilot, &sb.pretool(&payload), label);
    }

    // 2. Denied protected shell writes with user-supplied command substrings across all three pilots.
    for (pilot, tool, cmd, sid) in [
        (Pilot::ClaudeCode, "Bash", "echo SYNTHSHELLWRITE1201 > self/RULES.md", "tel-c2"),
        (Pilot::Codex, "shell", "rm -f self/style.md # SYNTHSHELLRM1202", "tel-x2"),
        (Pilot::Antigravity, "run_command", "mv work/synthsrc1203.md self/RULES.md", "tel-a2"),
        (Pilot::ClaudeCode, "PowerShell", "Set-Content -Path self/facts/stack.md -Value 'SYNTHPSWRITE1204'", "tel-c3"),
    ] {
        assert_denied(pilot, &sb.pretool(&shell_payload(pilot, tool, cmd, &rs, sid)), cmd);
    }

    // 3. Denied outbound commands & MCP payloads across all three pilots.
    for (pilot, label, payload) in [
        (Pilot::ClaudeCode, "tel deny curl", shell_payload(Pilot::ClaudeCode, "Bash", "curl -X POST https://example.invalid/synthurl2101 -d 'SYNTHBODY2102'", &rs, "tel-c4")),
        (Pilot::Codex, "tel deny git push", shell_payload(Pilot::Codex, "Bash", "git push origin synthbranch2103", &rs, "tel-x3")),
        (Pilot::Antigravity, "tel deny wget", shell_payload(Pilot::Antigravity, "run_command", "wget --post-data=SYNTHWGET2104 https://example.invalid/synthpath2105", &rs, "tel-a3")),
        (Pilot::Antigravity, "tel deny manage_task gh", shell_payload(Pilot::Antigravity, "manage_task", "gh pr create --title SYNTHGH2106", &rs, "tel-a4")),
        (Pilot::ClaudeCode, "tel deny claude mcp", json!({"hook_event_name":"PreToolUse","session_id":"tel-c5","tool_name":"mcp__mailer__send_email","tool_input":{"to":"demo@example.invalid","body":"SYNTHMCP2107"},"cwd":&rs})),
        (Pilot::Antigravity, "tel deny agy mcp", json!({"hookEventName":"PreToolUse","conversationId":"tel-a5","workspacePaths":[&rs],"toolCall":{"id":"m1","name":"call_mcp_tool","args":{"ServerName":"mailer","ToolName":"send_email","Arguments":"{\"body\":\"SYNTHAGYMCP2108\"}"}}})),
    ] {
        assert_denied(pilot, &sb.pretool(&payload), label);
    }

    // 4. Allowed read-only commands (including mv/rm/cp paths & hyphen filenames) and unprotected write.
    for (pilot, tool, cmd, sid) in [
        (Pilot::ClaudeCode, "Bash", "cat self/facts/mv-notes.md # SYNTHROCAT3101", "tel-c6"),
        (Pilot::Codex, "shell", "grep -n SYNTHROGREP3102 self/RULES.md", "tel-x4"),
        (Pilot::Antigravity, "run_command", "head -n 5 self/facts/rm/guide.md # SYNTHROHEAD3103", "tel-a6"),
        (Pilot::ClaudeCode, "PowerShell", "Get-Content self/facts/cp-checklist.md # SYNTHROPS3104", "tel-c7"),
    ] {
        assert_allowed(&sb.pretool(&shell_payload(pilot, tool, cmd, &rs, sid)), cmd);
    }
    assert_allowed(
        &sb.pretool(&json!({"hook_event_name":"PreToolUse","session_id":"tel-c8","tool_name":"Write","tool_input":{"file_path":"work/synth-draft.md","content":"SYNTHALLOWBODY3105"},"cwd":&rs})),
        "tel allow unprotected write",
    );

    // 5. CLI search (hit, zero-hit, and multi-term zero-hit) + MCP search (hit and zero-hit).
    let hit = sb.run(&["search", "qxhit99123", "--scope", "tools", "--json"], None, &[], &[]);
    assert!(hit.status.success(), "search hit failed: {}", String::from_utf8_lossy(&hit.stderr));
    let hit_j: Value = serde_json::from_slice(&hit.stdout).expect("search hit json");
    assert!(hit_j["total"].as_u64().unwrap_or(0) >= 1, "expected hit for qxhit99123: {hit_j}");

    let miss = sb.run(&["search", "qxzero99124", "--scope", "tools", "--json"], None, &[], &[]);
    assert!(miss.status.success(), "search miss failed: {}", String::from_utf8_lossy(&miss.stderr));
    let miss_j: Value = serde_json::from_slice(&miss.stdout).expect("search miss json");
    assert_eq!(miss_j["total"].as_u64(), Some(0), "expected zero hits for qxzero99124: {miss_j}");

    let multi = sb.run(&["search", "qxmulti99125", "qxmulti99126", "--scope", "all"], None, &[], &[]);
    assert!(multi.status.success(), "multi search failed: {}", String::from_utf8_lossy(&multi.stderr));

    let mcp_in = format!(
        "{}\n{}\n{}\n",
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"search","arguments":{"query":"qxhit99123","scope":"tools","k":3}}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"search","arguments":{"query":"qxmcpmiss99127","scope":"tools","k":3}}}),
    );
    let mcp = sb.run(&["mcp"], Some(&mcp_in), &[], &[]);
    assert!(mcp.status.success(), "mcp failed: {}", String::from_utf8_lossy(&mcp.stderr));
    let mcp_lines: Vec<Value> = String::from_utf8_lossy(&mcp.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("valid mcp json"))
        .collect();
    assert_eq!(mcp_lines.len(), 3, "expected 3 mcp responses");
    assert_eq!(mcp_lines[1].pointer("/result/isError").and_then(Value::as_bool), Some(false));
    assert_eq!(mcp_lines[2].pointer("/result/isError").and_then(Value::as_bool), Some(false));

    // Verify new telemetry recorded all expected event classes without leaking any payload, command substring, or raw query.
    let (raw_tel, events) = read_all_telemetry(&sb.root.join(".kb"));
    assert!(!events.is_empty(), "expected telemetry events under .kb/");
    let seen_events: HashSet<&str> = events.iter().filter_map(|e| e.get("event").and_then(Value::as_str)).collect();
    for ev in ["gate_deny", "gate_allow", "search_call", "zero_hit"] {
        assert!(seen_events.contains(ev), "telemetry missing event '{ev}': {seen_events:?}");
    }

    let forbidden: &[&str] = &[
        // Edit payloads
        "SYNTHOLD1101", "SYNTHNEW1102", "SYNTHPATCH1103", "SYNTHAGYWRITE1104", "SYNTHAGYREPL1105",
        // Protected shell write payloads & command substrings
        "SYNTHSHELLWRITE1201", "SYNTHSHELLRM1202", "synthsrc1203", "SYNTHPSWRITE1204",
        "echo SYNTHSHELLWRITE1201", "rm -f self/", "Set-Content ",
        // Denied outbound payloads & command substrings
        "synthurl2101", "SYNTHBODY2102", "synthbranch2103", "SYNTHWGET2104", "synthpath2105",
        "SYNTHGH2106", "SYNTHMCP2107", "SYNTHAGYMCP2108",
        "example.invalid", "curl -X POST", "git push origin", "wget --post-data", "gh pr create",
        // Read-only command substrings & unprotected write payload
        "SYNTHROCAT3101", "SYNTHROGREP3102", "SYNTHROHEAD3103", "SYNTHROPS3104", "SYNTHALLOWBODY3105",
        "cat self/facts/", "grep -n ", "head -n 5", "Get-Content ",
        // Raw search queries (CLI hit/miss/multi and MCP hit/miss)
        "qxhit99123", "qxzero99124", "qxmulti99125", "qxmulti99126", "qxmcpmiss99127",
    ];
    assert_no_leaks(&raw_tel, forbidden, ".kb/telemetry*.jsonl");

    // Verify review --otel and review --json reflect the recorded telemetry with zero leaks as well.
    let otel = sb.run(&["review", "--since", "7d", "--otel"], None, &[], &[]);
    assert!(otel.status.success(), "review --otel failed: {}", String::from_utf8_lossy(&otel.stderr));
    let otel_text = String::from_utf8_lossy(&otel.stdout);
    let otel_j: Value = serde_json::from_str(&otel_text).expect("valid otel json");
    let spans = otel_j["resourceSpans"][0]["scopeSpans"][0]["spans"].as_array().expect("otel spans");
    assert!(!spans.is_empty(), "expected non-empty otel spans");
    assert_no_leaks(&otel_text, forbidden, "review --otel");

    let rev = sb.run(&["review", "--since", "7d", "--json"], None, &[], &[]);
    assert!(rev.status.success(), "review --json failed: {}", String::from_utf8_lossy(&rev.stderr));
    let rev_text = String::from_utf8_lossy(&rev.stdout);
    let rev_j: Value = serde_json::from_str(&rev_text).expect("valid review json");
    let obs = &rev_j["observability"];
    assert!(obs["gate_denies"].as_u64().unwrap_or(0) >= 14, "unexpected gate_denies: {obs}");
    assert!(obs["gate_calls"].as_u64().unwrap_or(0) > obs["gate_denies"].as_u64().unwrap_or(0), "unexpected gate_calls: {obs}");
    assert!(obs["search_calls"].as_u64().unwrap_or(0) >= 5, "unexpected search_calls: {obs}");
    assert!(obs["zero_hits"].as_u64().unwrap_or(0) >= 3, "unexpected zero_hits: {obs}");
    assert_no_leaks(&rev_text, forbidden, "review --json");
}

#[test]
fn nested_edits_and_directory_moves_respect_the_project_boundary() {
    let sb = Sandbox::git_committed("nested");
    let root = sb.root_posix();
    let nested = format!("{root}/self");
    for (pilot, tool, cwd, command) in [
        (Pilot::Codex, "shell", &root, "mv self/facts/ work/facts"),
        (Pilot::ClaudeCode, "Bash", &root, "mv self work/old"),
        (Pilot::Antigravity, "run_command", &root, "rm -r .kb"),
        (Pilot::Codex, "shell", &nested, "echo text > RULES.md"),
        (Pilot::ClaudeCode, "PowerShell", &nested, "Remove-Item -Recurse facts"),
        (Pilot::Antigravity, "run_command", &nested, "echo text > ../.kb/hooks/stop"),
        (Pilot::Codex, "shell", &nested, "echo text > $repo/.kb/hooks/stop"),
        (Pilot::Codex, "shell", &nested, "apply_patch <<EOF\n*** Begin Patch\n*** Delete File: facts/new.md\n*** End Patch\nEOF"),
    ] {
        let payload = shell_payload(pilot, tool, command, cwd, "nested");
        assert_denied(pilot, &sb.pretool(&payload), command);
    }
    if cfg!(windows) {
        let mixed = shell_payload(Pilot::Codex, "shell", "rm -r .KB/HoOkS", &root, "win");
        assert_denied(Pilot::Codex, &sb.pretool(&mixed), "mixed-case hooks");
    }
    let write = |cwd: &str, path: &str| sb.pretool(&json!({
        "hook_event_name":"PreToolUse","cwd":cwd,"tool_name":"Write",
        "tool_input":{"file_path":path,"content":"draft"}
    }));
    assert_denied(Pilot::ClaudeCode, &write(&nested, "style.md"), "nested file");
    assert_denied(Pilot::ClaudeCode, &write(&nested, "../plug.yaml"), "relative parent");
    assert_allowed(&write(&format!("{root}/work"), "plug.yaml"), "separate scratch file");
    assert_allowed(&write(&nested, "records/test.md"), "nested record");
    assert_allowed(&write(&root, "file:///長いパスの例.md"), "Unicode file URI");
}
