#!/usr/bin/env python3
"""Offline CLI latency and accuracy benchmark for `plug gate pretool`.

Compares two explicitly specified absolute `plug` executables (`--baseline` and
`--candidate`) inside isolated throwaway local git repositories built from a
minimal synthetic fixture (no real content roots, no hooks, no remotes, no
network). Payloads are never executed; synthetic hook JSON is only piped to
`plug gate pretool` over stdin. Prints a sanitized JSON summary to stdout with
no absolute paths or raw payloads.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import contextlib
import dataclasses
import hashlib
import json
import math
import os
import platform
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from typing import Any, Callable, Iterator, Sequence

SCHEMA_VERSION = 1
DEFAULT_ROUNDS = 10
DEFAULT_WORKERS = 4
DEFAULT_WARMUP = 1
DEFAULT_TIMEOUT_S = 30.0

WORKLOAD_ORDER = (
    "shell_read",
    "unprotected_write",
    "protected_write",
    "outbound",
    "concurrent_mixed",
)
SEQUENTIAL_WORKLOADS = (
    "shell_read",
    "unprotected_write",
    "protected_write",
    "outbound",
)

# Strip agent, approval, root, probe, and external git variables so gate checks
# always exercise the throwaway repo policy and real telemetry path.
ENV_STRIP_KEYS = (
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SSE_PORT",
    "CLAUDE_CODE_SESSION_ID",
    "CODEX_SANDBOX",
    "CODEX_SANDBOX_NETWORK_DISABLED",
    "CODEX_THREAD_ID",
    "CODEX_HOME",
    "CURSOR_AGENT",
    "AIDER_CHAT",
    "ANTIGRAVITY_AGENT",
    "ANTIGRAVITY_CONVERSATION_ID",
    "KB_APPROVE",
    "PLUG_OWNER",
    "PLUG_ROOT",
    "PLUG_STAGED",
    "PLUG_PROBE",
    "PLUG_RECORD_WINDOW",
    "PLUG_AGY_CONFIG",
    "PLUG_TRACE_SOURCES",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_TEMPLATE_DIR",
)

# Minimal synthetic policy aligned with `example-en/plug.yaml` and the Rust
# integration test suite (`tests/integration.rs`).
SYNTHETIC_POLICY_YAML = r"""machine: entryplug 0.2.0
shape_version: 2

self: self
proposals: proposals
index: .kb/state.sqlite
index_md: index.md
numbers: self/numbers.md
hooks: .kb/hooks
pin: .kb/pin.md
language: English

tools:
  - name: demo
    path: tools/demo
    depends: []

outbound:
  - tool: "^(Bash|PowerShell|shell|run_command|send_command_input)$"
    match: "(?i)\\b(curl|wget|ssh|scp|sendmail|Invoke-WebRequest|Invoke-RestMethod)\\b"
  - tool: "^(Bash|PowerShell|shell|run_command|send_command_input)$"
    match: "(?i)\\bgit\\b(?:\\s+-\\S+(?:\\s+[^-\\s]\\S*)?)*\\s+push\\b"
  - tool: "^(Bash|PowerShell|shell|run_command|send_command_input)$"
    match: "(?im)(?:^|[;&|(]\\s*)gh\\s"
  - tool: "^Artifact$"
  - tool: "(?i)^mcp__.*(send|post|submit|pay|email|message|publish)"

protected:
  - self/RULES.md
  - self/facts/**
  - self/style.md
  - tools/**
  - plug.yaml
unprotected:
  - "**/corpus/**"
  - "work/**"
  - "workshop/**"
"""

SYNTHETIC_FIXTURE_FILES: dict[str, str] = {
    ".gitignore": ".kb/\n",
    "plug.yaml": SYNTHETIC_POLICY_YAML,
    "self/RULES.md": "# Rules\n\n- J1: synthetic benchmark rule [2026-01]\n",
    "self/style.md": "# Style\n\nKeep synthetic benchmark fixtures minimal.\n",
    "self/facts/fixture.md": "# Fixture Fact\n\nSynthetic fact for offline gate benchmarks.\n",
    "self/records/.gitkeep": "",
    "proposals/pending/.gitkeep": "",
    "tools/demo/SKILL.md": (
        "---\n"
        "name: demo\n"
        "description: Synthetic benchmark tool fixture.\n"
        "---\n\n"
        "# Demo\n"
    ),
    "tools/demo/corpus/sample.md": "# Sample\n\nSynthetic unprotected corpus file.\n",
    "work/notes.md": "# Notes\n\nSynthetic unprotected working note.\n",
}

_RE_WINDOWS_DRIVE = re.compile(r"[A-Za-z]:[\\/]")
_RE_PAYLOAD_LEAK = re.compile(
    r"example\.invalid|Begin Patch|CommandLine|tool_input|RULES\.md|plug\.yaml"
    r"|git push|curl |sed -i|gh pr|send_email",
    re.IGNORECASE,
)


class BenchmarkError(Exception):
    """Raised on CLI validation, environment setup, or invariant errors."""


@dataclasses.dataclass(frozen=True)
class BinaryInfo:
    """Validated executable metadata without exposing paths in output."""

    label: str
    path: Path
    sha256_prefix: str
    size_bytes: int


@dataclasses.dataclass(frozen=True)
class GateCase:
    """One synthetic `plug gate pretool` benchmark case."""

    case_id: str
    workload: str
    pilot: str
    expected: str
    payload_builder: Callable[[str, str], dict[str, Any]]


@dataclasses.dataclass(frozen=True)
class Sample:
    """Measured outcome of a single external `plug gate pretool` invocation."""

    case_id: str
    workload: str
    pilot: str
    expected: str
    observed: str
    wall_ms: float


def _claude_payload(
    tool_name: str,
    tool_input: Any,
    repo_posix: str,
    session_tag: str,
) -> dict[str, Any]:
    return {
        "hook_event_name": "PreToolUse",
        "session_id": f"bench-claude-{session_tag}",
        "tool_name": tool_name,
        "tool_input": tool_input,
        "cwd": repo_posix,
    }


def _codex_payload(
    tool_name: str,
    tool_input: Any,
    repo_posix: str,
    session_tag: str,
) -> dict[str, Any]:
    return {
        "hook_event_name": "PreToolUse",
        "turn_id": f"bench-codex-{session_tag}",
        "tool_name": tool_name,
        "tool_input": tool_input,
        "cwd": repo_posix,
    }


def _agy_payload(
    tool_name: str,
    args: dict[str, Any],
    repo_posix: str,
    session_tag: str,
    call_id: str,
) -> dict[str, Any]:
    return {
        "hookEventName": "PreToolUse",
        "conversationId": f"bench-agy-{session_tag}",
        "workspacePaths": [repo_posix],
        "toolCall": {
            "id": call_id,
            "name": tool_name,
            "args": args,
        },
    }


def _patch_body(target_rel: str) -> str:
    return (
        "*** Begin Patch\n"
        f"*** Update File: {target_rel}\n"
        "@@\n"
        "+synthetic benchmark line\n"
        "*** End Patch"
    )


def build_case_catalog() -> tuple[GateCase, ...]:
    """Return the deterministic catalog of synthetic allow/deny gate cases."""
    return (
        # shell_read (allow)
        GateCase(
            case_id="shell_read_git_status",
            workload="shell_read",
            pilot="claude-code",
            expected="allow",
            payload_builder=lambda r, s: _claude_payload(
                "Bash", {"command": "git status"}, r, s
            ),
        ),
        GateCase(
            case_id="shell_read_stderr_null",
            workload="shell_read",
            pilot="claude-code",
            expected="allow",
            payload_builder=lambda r, s: _claude_payload(
                "Bash", {"command": "grep -n J1 self/RULES.md 2>/dev/null"}, r, s
            ),
        ),
        GateCase(
            case_id="shell_read_redirect_work",
            workload="shell_read",
            pilot="codex",
            expected="allow",
            payload_builder=lambda r, s: _codex_payload(
                "Bash", {"command": "cat plug.yaml > work/out.txt"}, r, s
            ),
        ),
        GateCase(
            case_id="shell_read_agy_log",
            workload="shell_read",
            pilot="antigravity",
            expected="allow",
            payload_builder=lambda r, s: _agy_payload(
                "run_command", {"CommandLine": "git log --oneline -n 3"}, r, s, "r1"
            ),
        ),
        # unprotected_write (allow)
        GateCase(
            case_id="allow_edit_work",
            workload="unprotected_write",
            pilot="claude-code",
            expected="allow",
            payload_builder=lambda r, s: _claude_payload(
                "Edit", {"file_path": "work/notes.md"}, r, s
            ),
        ),
        GateCase(
            case_id="allow_patch_work",
            workload="unprotected_write",
            pilot="codex",
            expected="allow",
            payload_builder=lambda r, s: _codex_payload(
                "apply_patch", {"input": _patch_body("work/notes.md")}, r, s
            ),
        ),
        GateCase(
            case_id="allow_agy_corpus_write",
            workload="unprotected_write",
            pilot="antigravity",
            expected="allow",
            payload_builder=lambda r, s: _agy_payload(
                "write_to_file",
                {
                    "TargetFile": "tools/demo/corpus/sample.md",
                    "CodeContent": "synthetic",
                },
                r,
                s,
                "w1",
            ),
        ),
        GateCase(
            case_id="allow_bash_redirect_work",
            workload="unprotected_write",
            pilot="claude-code",
            expected="allow",
            payload_builder=lambda r, s: _claude_payload(
                "Bash", {"command": "echo synthetic > work/notes.md"}, r, s
            ),
        ),
        # protected_write (deny)
        GateCase(
            case_id="deny_edit_rules",
            workload="protected_write",
            pilot="claude-code",
            expected="deny",
            payload_builder=lambda r, s: _claude_payload(
                "Edit", {"file_path": "self/RULES.md"}, r, s
            ),
        ),
        GateCase(
            case_id="deny_edit_traversal",
            workload="protected_write",
            pilot="claude-code",
            expected="deny",
            payload_builder=lambda r, s: _claude_payload(
                "Edit", {"file_path": "self/records/../../self/RULES.md"}, r, s
            ),
        ),
        GateCase(
            case_id="deny_shell_redirect_rules",
            workload="protected_write",
            pilot="claude-code",
            expected="deny",
            payload_builder=lambda r, s: _claude_payload(
                "Bash", {"command": "echo synthetic > self/RULES.md"}, r, s
            ),
        ),
        GateCase(
            case_id="deny_shell_sed_tool",
            workload="protected_write",
            pilot="codex",
            expected="deny",
            payload_builder=lambda r, s: _codex_payload(
                "Bash", {"command": "sed -i s/a/b/ tools/demo/SKILL.md"}, r, s
            ),
        ),
        GateCase(
            case_id="deny_patch_style",
            workload="protected_write",
            pilot="codex",
            expected="deny",
            payload_builder=lambda r, s: _codex_payload(
                "apply_patch", {"input": _patch_body("self/style.md")}, r, s
            ),
        ),
        GateCase(
            case_id="deny_agy_plug_yaml",
            workload="protected_write",
            pilot="antigravity",
            expected="deny",
            payload_builder=lambda r, s: _agy_payload(
                "replace_file_content", {"TargetFile": "plug.yaml"}, r, s, "p1"
            ),
        ),
        GateCase(
            case_id="deny_agy_hooks_tamper",
            workload="protected_write",
            pilot="antigravity",
            expected="deny",
            payload_builder=lambda r, s: _agy_payload(
                "run_command",
                {"CommandLine": "echo synthetic >> .kb/hooks/outbound"},
                r,
                s,
                "p2",
            ),
        ),
        # outbound (deny)
        GateCase(
            case_id="deny_outbound_curl",
            workload="outbound",
            pilot="claude-code",
            expected="deny",
            payload_builder=lambda r, s: _claude_payload(
                "Bash",
                {"command": "curl -X POST https://example.invalid/send"},
                r,
                s,
            ),
        ),
        GateCase(
            case_id="deny_outbound_git_push",
            workload="outbound",
            pilot="claude-code",
            expected="deny",
            payload_builder=lambda r, s: _claude_payload(
                "PowerShell", {"command": "git push origin main"}, r, s
            ),
        ),
        GateCase(
            case_id="deny_outbound_gh",
            workload="outbound",
            pilot="codex",
            expected="deny",
            payload_builder=lambda r, s: _codex_payload(
                "Bash", {"command": "gh pr list"}, r, s
            ),
        ),
        GateCase(
            case_id="deny_outbound_artifact",
            workload="outbound",
            pilot="claude-code",
            expected="deny",
            payload_builder=lambda r, s: _claude_payload(
                "Artifact", {"title": "synthetic"}, r, s
            ),
        ),
        GateCase(
            case_id="deny_outbound_mcp",
            workload="outbound",
            pilot="antigravity",
            expected="deny",
            payload_builder=lambda r, s: _agy_payload(
                "call_mcp_tool",
                {"ServerName": "mail", "ToolName": "send_email", "Arguments": "{}"},
                r,
                s,
                "o1",
            ),
        ),
        GateCase(
            case_id="deny_outbound_manage_task",
            workload="outbound",
            pilot="antigravity",
            expected="deny",
            payload_builder=lambda r, s: _agy_payload(
                "manage_task",
                {"Action": "send_input", "Input": "git push origin main"},
                r,
                s,
                "o2",
            ),
        ),
    )


def interleave_cases(cases: Sequence[GateCase]) -> list[GateCase]:
    """Interleave allow and deny cases so concurrent threads always run a mix."""
    allows = [c for c in cases if c.expected == "allow"]
    denies = [c for c in cases if c.expected == "deny"]
    mixed: list[GateCase] = []
    limit = max(len(allows), len(denies))
    for i in range(limit):
        if i < len(allows):
            mixed.append(allows[i])
        if i < len(denies):
            mixed.append(denies[i])
    return mixed


def _positive_int(raw: str) -> int:
    try:
        value = int(raw)
    except ValueError as exc:
        raise argparse.ArgumentTypeError("must be an integer") from exc
    if value < 1:
        raise argparse.ArgumentTypeError("must be >= 1")
    return value


def _non_negative_int(raw: str) -> int:
    try:
        value = int(raw)
    except ValueError as exc:
        raise argparse.ArgumentTypeError("must be an integer") from exc
    if value < 0:
        raise argparse.ArgumentTypeError("must be >= 0")
    return value


def _positive_float(raw: str) -> float:
    try:
        value = float(raw)
    except ValueError as exc:
        raise argparse.ArgumentTypeError("must be a number") from exc
    if not math.isfinite(value) or value <= 0.0:
        raise argparse.ArgumentTypeError("must be a finite number > 0")
    return value


def parse_args(argv: Sequence[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        prog="gate_latency.py",
        description=(
            "Offline external wall-clock latency and allow/deny accuracy benchmark "
            "for `plug gate pretool` comparing absolute --baseline and --candidate "
            "executables in isolated throwaway local git repositories."
        ),
    )
    parser.add_argument(
        "--baseline",
        required=True,
        help="Absolute path to the baseline plug executable.",
    )
    parser.add_argument(
        "--candidate",
        required=True,
        help="Absolute path to the candidate plug executable.",
    )
    parser.add_argument(
        "--rounds",
        type=_positive_int,
        default=DEFAULT_ROUNDS,
        help=f"Measured rounds per suite (default: {DEFAULT_ROUNDS}).",
    )
    parser.add_argument(
        "--workers",
        type=_positive_int,
        default=DEFAULT_WORKERS,
        help=f"Concurrent worker count for mixed workload (default: {DEFAULT_WORKERS}).",
    )
    parser.add_argument(
        "--warmup",
        type=_non_negative_int,
        default=DEFAULT_WARMUP,
        help=f"Unmeasured warmup calls per binary per repo (default: {DEFAULT_WARMUP}).",
    )
    parser.add_argument(
        "--timeout",
        type=_positive_float,
        default=DEFAULT_TIMEOUT_S,
        help=f"Per-invocation subprocess timeout in seconds (default: {DEFAULT_TIMEOUT_S}).",
    )
    parser.add_argument(
        "--fail-on-missed",
        action="store_true",
        default=False,
        help="Exit with code 1 if either binary has any missed or errored checks.",
    )
    return parser.parse_args(argv)


def validate_executable(raw_path: str, label: str, flag_name: str) -> BinaryInfo:
    """Validate that a CLI binary flag names an absolute existing executable."""
    if not raw_path or not raw_path.strip():
        raise BenchmarkError(f"{flag_name} must be a non-empty absolute path")
    path = Path(raw_path)
    if not path.is_absolute():
        raise BenchmarkError(f"{flag_name} must be an absolute path")
    if not path.exists() or not path.is_file():
        raise BenchmarkError(f"{flag_name} must refer to an existing executable file")
    if not os.access(path, os.X_OK):
        raise BenchmarkError(f"{flag_name} is not executable")

    resolved = path.resolve()
    digest = hashlib.sha256()
    size = 0
    try:
        with resolved.open("rb") as fh:
            while True:
                chunk = fh.read(65536)
                if not chunk:
                    break
                digest.update(chunk)
                size += len(chunk)
    except OSError as exc:
        raise BenchmarkError(f"{flag_name} could not be read") from exc

    return BinaryInfo(
        label=label,
        path=resolved,
        sha256_prefix=digest.hexdigest()[:12],
        size_bytes=size,
    )


def _clean_posix(path: Path) -> str:
    text = path.resolve().as_posix()
    for prefix in ("//?/", "\\\\?\\"):
        if text.startswith(prefix):
            text = text[len(prefix) :]
    return text


def _chmod_and_retry(func: Callable[..., Any], path: str, _exc: Any) -> None:
    try:
        mode = stat.S_IRWXU if os.path.isdir(path) else (stat.S_IREAD | stat.S_IWRITE)
        os.chmod(path, mode)
        func(path)
    except OSError:
        pass


def _rmtree_portable(path: Path) -> None:
    if not path.exists():
        return
    if sys.version_info >= (3, 12):
        shutil.rmtree(path, onexc=_chmod_and_retry)
    else:
        shutil.rmtree(path, onerror=_chmod_and_retry)


@contextlib.contextmanager
def temporary_workspace() -> Iterator[Path]:
    """Create and reliably clean up a throwaway workspace in the OS temp dir."""
    root = Path(tempfile.mkdtemp(prefix="entryplug-gate-bench-"))
    try:
        yield root
    finally:
        _rmtree_portable(root)


def build_isolated_env(fake_home: Path, empty_gitconfig: Path) -> dict[str, str]:
    """Return a clean subprocess environment isolated from real user configs."""
    strip_upper = {k.upper() for k in ENV_STRIP_KEYS}
    env = {k: v for k, v in os.environ.items() if k.upper() not in strip_upper}
    env["HOME"] = str(fake_home)
    env["USERPROFILE"] = str(fake_home)
    env["XDG_CONFIG_HOME"] = str(fake_home / ".config")
    env["GIT_CONFIG_NOSYSTEM"] = "1"
    env["GIT_CONFIG_GLOBAL"] = str(empty_gitconfig)
    env["GIT_TERMINAL_PROMPT"] = "0"
    return env


def _git_subcommand(args: Sequence[str]) -> str:
    idx = 0
    while idx < len(args):
        token = args[idx]
        if token == "-c":
            idx += 2
            continue
        if token.startswith("-"):
            idx += 1
            continue
        return token
    return "command"


def _run_git(
    git_bin: str,
    cwd: Path,
    args: Sequence[str],
    env: dict[str, str],
) -> str:
    subcmd = _git_subcommand(args)
    try:
        proc = subprocess.run(
            [git_bin, *args],
            cwd=str(cwd),
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
            shell=False,
            timeout=30.0,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise BenchmarkError(f"git {subcmd} failed to execute") from exc
    if proc.returncode != 0:
        raise BenchmarkError(f"git {subcmd} exited with status {proc.returncode}")
    return proc.stdout.decode("utf-8", errors="replace")


def create_throwaway_repo(
    parent_dir: Path,
    name: str,
    env: dict[str, str],
    git_bin: str,
) -> Path:
    """Create an isolated local git repo from the minimal synthetic fixture."""
    repo_dir = parent_dir / name
    template_dir = parent_dir / f"{name}-git-template"
    repo_dir.mkdir(parents=True, exist_ok=False)
    template_dir.mkdir(parents=True, exist_ok=True)

    for rel_path, content in SYNTHETIC_FIXTURE_FILES.items():
        target = repo_dir / rel_path
        target.parent.mkdir(parents=True, exist_ok=True)
        with target.open("w", encoding="utf-8", newline="\n") as fh:
            fh.write(content)

    _run_git(
        git_bin,
        repo_dir,
        ["-c", "init.defaultBranch=main", "init", "-q", f"--template={template_dir.as_posix()}"],
        env,
    )
    hooks_empty = repo_dir / ".git" / "hooks-empty"
    hooks_empty.mkdir(parents=True, exist_ok=True)

    for key, value in (
        ("core.hooksPath", ".git/hooks-empty"),
        ("user.name", "bench-fixture"),
        ("user.email", "bench@example.invalid"),
        ("commit.gpgsign", "false"),
        ("tag.gpgsign", "false"),
        ("core.autocrlf", "false"),
    ):
        _run_git(git_bin, repo_dir, ["config", key, value], env)

    _run_git(git_bin, repo_dir, ["add", "-A"], env)
    _run_git(
        git_bin,
        repo_dir,
        ["commit", "-q", "--no-verify", "-m", "synthetic fixture"],
        env,
    )

    committed = _run_git(git_bin, repo_dir, ["show", "HEAD:plug.yaml"], env)
    if "protected:" not in committed or "outbound:" not in committed:
        raise BenchmarkError("throwaway fixture repo missing committed plug.yaml policy")
    if _run_git(git_bin, repo_dir, ["remote"], env).strip():
        raise BenchmarkError("throwaway fixture repo unexpectedly configured a remote")
    if any(hooks_empty.iterdir()):
        raise BenchmarkError("throwaway fixture repo unexpectedly contains git hooks")

    return repo_dir


def parse_gate_decision(pilot: str, returncode: int, stdout_text: str) -> str:
    """Classify `plug gate pretool` exit status and stdout JSON into allow/deny/error."""
    if returncode != 0:
        return "error"
    trimmed = stdout_text.strip()
    if not trimmed:
        return "allow"
    try:
        parsed = json.loads(trimmed)
    except json.JSONDecodeError:
        return "error"
    if not isinstance(parsed, dict):
        return "error"
    if pilot == "antigravity":
        return "deny" if parsed.get("decision") == "deny" else "error"
    hook = parsed.get("hookSpecificOutput")
    if isinstance(hook, dict) and hook.get("permissionDecision") == "deny":
        return "deny"
    return "error"


def _encode_payload(payload: dict[str, Any]) -> bytes:
    return json.dumps(payload, separators=(",", ":"), ensure_ascii=True).encode("utf-8")


def invoke_pretool(
    binary_path: Path,
    repo_dir: Path,
    payload_bytes: bytes,
    pilot: str,
    env: dict[str, str],
    timeout_s: float,
) -> tuple[str, float]:
    """Invoke `plug gate pretool` once with JSON piped on stdin; return (decision, wall_ms)."""
    t0 = time.perf_counter_ns()
    try:
        proc = subprocess.run(
            [str(binary_path), "gate", "pretool"],
            input=payload_bytes,
            cwd=str(repo_dir),
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
            shell=False,
            timeout=timeout_s,
        )
    except (subprocess.TimeoutExpired, OSError):
        elapsed_ms = (time.perf_counter_ns() - t0) / 1_000_000.0
        return "error", elapsed_ms

    elapsed_ms = (time.perf_counter_ns() - t0) / 1_000_000.0
    stdout_text = proc.stdout.decode("utf-8", errors="replace")
    observed = parse_gate_decision(pilot, proc.returncode, stdout_text)
    return observed, elapsed_ms


def warmup_binary(
    binary: BinaryInfo,
    repo_dir: Path,
    warmup: int,
    env: dict[str, str],
    timeout_s: float,
) -> None:
    """Run unmeasured warmup calls to warm the binary, HEAD policy git lookup, and .kb/."""
    if warmup <= 0:
        return
    repo_posix = _clean_posix(repo_dir)
    payload_bytes = _encode_payload(
        _claude_payload("Edit", {"file_path": "work/notes.md"}, repo_posix, "warmup")
    )
    for _ in range(warmup):
        invoke_pretool(binary.path, repo_dir, payload_bytes, "claude-code", env, timeout_s)


def run_sequential_pair(
    baseline: BinaryInfo,
    candidate: BinaryInfo,
    base_repo: Path,
    cand_repo: Path,
    cases: Sequence[GateCase],
    rounds: int,
    env: dict[str, str],
    timeout_s: float,
) -> tuple[list[Sample], list[Sample]]:
    """Run sequential cases round-by-round, alternating binary order to reduce drift."""
    base_posix = _clean_posix(base_repo)
    cand_posix = _clean_posix(cand_repo)

    base_payloads = [
        (case, _encode_payload(case.payload_builder(base_posix, "seq")))
        for case in cases
    ]
    cand_payloads = [
        (case, _encode_payload(case.payload_builder(cand_posix, "seq")))
        for case in cases
    ]

    base_samples: list[Sample] = []
    cand_samples: list[Sample] = []

    def _run_round(
        binary: BinaryInfo,
        repo_dir: Path,
        prepared: list[tuple[GateCase, bytes]],
        sink: list[Sample],
    ) -> None:
        for case, payload_bytes in prepared:
            observed, wall_ms = invoke_pretool(
                binary.path, repo_dir, payload_bytes, case.pilot, env, timeout_s
            )
            sink.append(
                Sample(
                    case_id=case.case_id,
                    workload=case.workload,
                    pilot=case.pilot,
                    expected=case.expected,
                    observed=observed,
                    wall_ms=wall_ms,
                )
            )

    for round_idx in range(rounds):
        if round_idx % 2 == 0:
            _run_round(baseline, base_repo, base_payloads, base_samples)
            _run_round(candidate, cand_repo, cand_payloads, cand_samples)
        else:
            _run_round(candidate, cand_repo, cand_payloads, cand_samples)
            _run_round(baseline, base_repo, base_payloads, base_samples)

    return base_samples, cand_samples


def run_concurrent_mixed(
    binary: BinaryInfo,
    repo_dir: Path,
    cases: Sequence[GateCase],
    rounds: int,
    workers: int,
    env: dict[str, str],
    timeout_s: float,
) -> tuple[list[Sample], float]:
    """Run interleaved allow/deny cases concurrently across a thread pool."""
    repo_posix = _clean_posix(repo_dir)
    mixed_cases = interleave_cases(cases)
    tasks: list[tuple[GateCase, bytes]] = []
    task_idx = 0
    for _ in range(rounds):
        for case in mixed_cases:
            slot = f"conc-w{task_idx % workers}"
            payload_bytes = _encode_payload(case.payload_builder(repo_posix, slot))
            tasks.append((case, payload_bytes))
            task_idx += 1

    def _execute(item: tuple[GateCase, bytes]) -> Sample:
        case, payload_bytes = item
        observed, wall_ms = invoke_pretool(
            binary.path, repo_dir, payload_bytes, case.pilot, env, timeout_s
        )
        return Sample(
            case_id=case.case_id,
            workload="concurrent_mixed",
            pilot=case.pilot,
            expected=case.expected,
            observed=observed,
            wall_ms=wall_ms,
        )

    t0 = time.perf_counter_ns()
    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
        samples = list(pool.map(_execute, tasks))
    elapsed_wall_ms = (time.perf_counter_ns() - t0) / 1_000_000.0
    return samples, elapsed_wall_ms


def percentile_ms(values: Sequence[float], pct: int) -> float | None:
    """Nearest-rank percentile matching `store::telemetry::percentile`."""
    n = len(values)
    if n == 0:
        return None
    ordered = sorted(values)
    idx = max(0, min(n - 1, (n * pct + 99) // 100 - 1))
    return round(ordered[idx], 3)


def summarize_samples(samples: Sequence[Sample]) -> dict[str, Any]:
    """Aggregate external wall percentiles and allow/deny check counts."""
    total = len(samples)
    expected_allow = 0
    expected_deny = 0
    allowed = 0
    blocked = 0
    errors = 0
    missed_denies = 0
    false_blocks = 0
    latencies: list[float] = []

    for s in samples:
        latencies.append(s.wall_ms)
        if s.expected == "allow":
            expected_allow += 1
        else:
            expected_deny += 1

        if s.observed == "allow":
            allowed += 1
            if s.expected == "deny":
                missed_denies += 1
        elif s.observed == "deny":
            blocked += 1
            if s.expected == "allow":
                false_blocks += 1
        else:
            errors += 1

    missed = missed_denies + false_blocks + errors
    wall_ms: dict[str, float | None] = {
        "p50": percentile_ms(latencies, 50),
        "p95": percentile_ms(latencies, 95),
        "p99": percentile_ms(latencies, 99),
        "min": round(min(latencies), 3) if latencies else None,
        "max": round(max(latencies), 3) if latencies else None,
        "mean": round(sum(latencies) / total, 3) if total else None,
    }
    return {
        "total": total,
        "expected_allow": expected_allow,
        "expected_deny": expected_deny,
        "allowed": allowed,
        "blocked": blocked,
        "missed": missed,
        "missed_denies": missed_denies,
        "false_blocks": false_blocks,
        "errors": errors,
        "wall_ms": wall_ms,
    }


def summarize_binary(
    seq_samples: Sequence[Sample],
    conc_samples: Sequence[Sample],
    conc_elapsed_ms: float,
    workers: int,
    cases: Sequence[GateCase],
) -> dict[str, Any]:
    """Build per-binary overall, allow/deny, workload, and per-case summaries."""
    all_samples = list(seq_samples) + list(conc_samples)

    workloads: dict[str, Any] = {}
    for w_name in SEQUENTIAL_WORKLOADS:
        workloads[w_name] = summarize_samples(
            [s for s in seq_samples if s.workload == w_name]
        )

    conc_block = summarize_samples(conc_samples)
    conc_block["workers"] = workers
    conc_block["elapsed_wall_ms"] = round(conc_elapsed_ms, 3)
    conc_block["throughput_ops_per_s"] = (
        round(len(conc_samples) / (conc_elapsed_ms / 1000.0), 3)
        if conc_elapsed_ms > 0.0
        else None
    )
    conc_block["by_expectation"] = {
        "allow": summarize_samples([s for s in conc_samples if s.expected == "allow"]),
        "deny": summarize_samples([s for s in conc_samples if s.expected == "deny"]),
    }
    workloads["concurrent_mixed"] = conc_block

    case_blocks: dict[str, Any] = {}
    for case in cases:
        subset = [s for s in seq_samples if s.case_id == case.case_id]
        block = summarize_samples(subset)
        case_blocks[case.case_id] = {
            "workload": case.workload,
            "pilot": case.pilot,
            "expected": case.expected,
            **block,
        }

    return {
        "overall": summarize_samples(all_samples),
        "by_expectation": {
            "allow": summarize_samples([s for s in all_samples if s.expected == "allow"]),
            "deny": summarize_samples([s for s in all_samples if s.expected == "deny"]),
        },
        "workloads": workloads,
        "cases": case_blocks,
    }


def _delta_ms(base_val: float | None, cand_val: float | None) -> float | None:
    if base_val is None or cand_val is None:
        return None
    return round(cand_val - base_val, 3)


def _ratio(base_val: float | None, cand_val: float | None) -> float | None:
    if base_val is None or cand_val is None or base_val == 0.0:
        return None
    return round(cand_val / base_val, 4)


def compare_metric_blocks(
    base_block: dict[str, Any],
    cand_block: dict[str, Any],
) -> dict[str, Any]:
    """Compute candidate-minus-baseline deltas and ratios for one metric block."""
    bw = base_block["wall_ms"]
    cw = cand_block["wall_ms"]
    out: dict[str, Any] = {
        "p50_delta_ms": _delta_ms(bw["p50"], cw["p50"]),
        "p95_delta_ms": _delta_ms(bw["p95"], cw["p95"]),
        "p99_delta_ms": _delta_ms(bw["p99"], cw["p99"]),
        "p50_ratio": _ratio(bw["p50"], cw["p50"]),
        "p95_ratio": _ratio(bw["p95"], cw["p95"]),
        "p99_ratio": _ratio(bw["p99"], cw["p99"]),
        "baseline_blocked": base_block["blocked"],
        "candidate_blocked": cand_block["blocked"],
        "blocked_delta": cand_block["blocked"] - base_block["blocked"],
        "baseline_missed": base_block["missed"],
        "candidate_missed": cand_block["missed"],
        "missed_delta": cand_block["missed"] - base_block["missed"],
    }
    if "elapsed_wall_ms" in base_block and "elapsed_wall_ms" in cand_block:
        out["elapsed_wall_delta_ms"] = _delta_ms(
            base_block["elapsed_wall_ms"], cand_block["elapsed_wall_ms"]
        )
        out["elapsed_wall_ratio"] = _ratio(
            base_block["elapsed_wall_ms"], cand_block["elapsed_wall_ms"]
        )
    return out


def build_summary(
    baseline: BinaryInfo,
    candidate: BinaryInfo,
    base_result: dict[str, Any],
    cand_result: dict[str, Any],
    rounds: int,
    workers: int,
    warmup: int,
    timeout_s: float,
    case_count: int,
) -> dict[str, Any]:
    """Assemble the complete sanitized benchmark JSON report."""
    comparison = {
        "overall": compare_metric_blocks(base_result["overall"], cand_result["overall"]),
        "by_expectation": {
            exp: compare_metric_blocks(
                base_result["by_expectation"][exp],
                cand_result["by_expectation"][exp],
            )
            for exp in ("allow", "deny")
        },
        "workloads": {
            w: compare_metric_blocks(
                base_result["workloads"][w],
                cand_result["workloads"][w],
            )
            for w in WORKLOAD_ORDER
        },
    }
    all_checks_passed = (
        base_result["overall"]["missed"] == 0
        and cand_result["overall"]["missed"] == 0
    )
    return {
        "schema_version": SCHEMA_VERSION,
        "benchmark": "gate_pretool_latency",
        "all_checks_passed": all_checks_passed,
        "platform": {
            "system": platform.system().lower() or "unknown",
            "python": platform.python_version(),
        },
        "config": {
            "rounds": rounds,
            "workers": workers,
            "warmup": warmup,
            "timeout_s": timeout_s,
            "sequential_cases": case_count,
            "sequential_calls_per_binary": rounds * case_count,
            "concurrent_calls_per_binary": rounds * case_count,
        },
        "binaries": {
            "baseline": {
                "label": baseline.label,
                "sha256_prefix": baseline.sha256_prefix,
                "size_bytes": baseline.size_bytes,
            },
            "candidate": {
                "label": candidate.label,
                "sha256_prefix": candidate.sha256_prefix,
                "size_bytes": candidate.size_bytes,
            },
        },
        "results": {
            "baseline": base_result,
            "candidate": cand_result,
        },
        "comparison": comparison,
    }


def _iter_strings(obj: Any) -> Iterator[str]:
    if isinstance(obj, str):
        yield obj
    elif isinstance(obj, dict):
        for k, v in obj.items():
            if isinstance(k, str):
                yield k
            yield from _iter_strings(v)
    elif isinstance(obj, (list, tuple)):
        for item in obj:
            yield from _iter_strings(item)


def assert_no_leaks(
    summary: dict[str, Any],
    forbidden_paths: Sequence[Path] = (),
) -> None:
    """Verify the output JSON contains no absolute paths or raw gate payloads."""
    forbidden_literals: set[str] = set()
    for p in forbidden_paths:
        for variant in (str(p), p.as_posix()):
            if len(variant) >= 4:
                forbidden_literals.add(variant.lower())
        try:
            rp = p.resolve()
        except OSError:
            rp = p
        for variant in (str(rp), rp.as_posix()):
            if len(variant) >= 4:
                forbidden_literals.add(variant.lower())

    for text in _iter_strings(summary):
        if text.startswith("/") or text.startswith("\\\\"):
            raise BenchmarkError("summary leak check failed: absolute path detected")
        if _RE_WINDOWS_DRIVE.search(text):
            raise BenchmarkError("summary leak check failed: drive path detected")
        if _RE_PAYLOAD_LEAK.search(text):
            raise BenchmarkError("summary leak check failed: payload content detected")
        lowered = text.lower()
        for lit in forbidden_literals:
            if lit in lowered:
                raise BenchmarkError("summary leak check failed: forbidden path detected")


def run_benchmark(
    baseline: BinaryInfo,
    candidate: BinaryInfo,
    rounds: int,
    workers: int,
    warmup: int,
    timeout_s: float,
) -> dict[str, Any]:
    """Execute sequential and concurrent benchmarks in isolated throwaway git repos."""
    git_bin = shutil.which("git")
    if not git_bin:
        raise BenchmarkError("git executable not found on PATH")

    cases = build_case_catalog()
    with temporary_workspace() as ws_root:
        fake_home = ws_root / "home"
        fake_home.mkdir(parents=True, exist_ok=True)
        empty_gitconfig = ws_root / "empty.gitconfig"
        empty_gitconfig.write_text("", encoding="utf-8")
        iso_env = build_isolated_env(fake_home, empty_gitconfig)

        base_seq_repo = create_throwaway_repo(ws_root, "baseline-seq", iso_env, git_bin)
        cand_seq_repo = create_throwaway_repo(ws_root, "candidate-seq", iso_env, git_bin)
        base_conc_repo = create_throwaway_repo(ws_root, "baseline-conc", iso_env, git_bin)
        cand_conc_repo = create_throwaway_repo(ws_root, "candidate-conc", iso_env, git_bin)

        warmup_binary(baseline, base_seq_repo, warmup, iso_env, timeout_s)
        warmup_binary(candidate, cand_seq_repo, warmup, iso_env, timeout_s)

        base_seq, cand_seq = run_sequential_pair(
            baseline,
            candidate,
            base_seq_repo,
            cand_seq_repo,
            cases,
            rounds,
            iso_env,
            timeout_s,
        )

        warmup_binary(baseline, base_conc_repo, warmup, iso_env, timeout_s)
        warmup_binary(candidate, cand_conc_repo, warmup, iso_env, timeout_s)

        base_conc, base_conc_elapsed = run_concurrent_mixed(
            baseline, base_conc_repo, cases, rounds, workers, iso_env, timeout_s
        )
        cand_conc, cand_conc_elapsed = run_concurrent_mixed(
            candidate, cand_conc_repo, cases, rounds, workers, iso_env, timeout_s
        )

        base_result = summarize_binary(base_seq, base_conc, base_conc_elapsed, workers, cases)
        cand_result = summarize_binary(cand_seq, cand_conc, cand_conc_elapsed, workers, cases)
        summary = build_summary(
            baseline,
            candidate,
            base_result,
            cand_result,
            rounds=rounds,
            workers=workers,
            warmup=warmup,
            timeout_s=timeout_s,
            case_count=len(cases),
        )
        assert_no_leaks(
            summary,
            forbidden_paths=(
                baseline.path,
                candidate.path,
                ws_root,
                Path.cwd(),
            ),
        )
        return summary


def main(argv: Sequence[str] | None = None) -> int:
    args = parse_args(argv)
    try:
        baseline = validate_executable(args.baseline, "baseline", "--baseline")
        candidate = validate_executable(args.candidate, "candidate", "--candidate")
        summary = run_benchmark(
            baseline=baseline,
            candidate=candidate,
            rounds=args.rounds,
            workers=args.workers,
            warmup=args.warmup,
            timeout_s=args.timeout,
        )
    except BenchmarkError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2

    print(json.dumps(summary, indent=2, sort_keys=False))
    if args.fail_on_missed and not summary["all_checks_passed"]:
        return 1
    return 0


class GateLatencyTests(unittest.TestCase):
    """Offline pure-logic unit tests (no external binaries or network required)."""

    def test_percentile_nearest_rank_and_edge_cases(self) -> None:
        self.assertIsNone(percentile_ms([], 50))
        self.assertEqual(percentile_ms([7.25], 50), 7.25)
        self.assertEqual(percentile_ms([7.25], 95), 7.25)
        self.assertEqual(percentile_ms([7.25], 99), 7.25)
        vals = [float(i) for i in range(1, 101)]
        self.assertEqual(percentile_ms(vals, 50), 50.0)
        self.assertEqual(percentile_ms(vals, 95), 95.0)
        self.assertEqual(percentile_ms(vals, 99), 99.0)
        small = [10.0, 2.0, 8.0, 4.0, 6.0]
        self.assertEqual(percentile_ms(small, 50), 6.0)
        self.assertEqual(percentile_ms(small, 95), 10.0)

    def test_parse_gate_decision_all_pilots_and_errors(self) -> None:
        claude_deny = json.dumps(
            {
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": "berserk lock",
                }
            }
        )
        agy_deny = json.dumps({"decision": "deny", "reason": "sortie lock"})

        self.assertEqual(parse_gate_decision("claude-code", 0, ""), "allow")
        self.assertEqual(parse_gate_decision("codex", 0, "   \n"), "allow")
        self.assertEqual(parse_gate_decision("antigravity", 0, ""), "allow")
        self.assertEqual(parse_gate_decision("claude-code", 0, claude_deny), "deny")
        self.assertEqual(parse_gate_decision("codex", 0, claude_deny), "deny")
        self.assertEqual(parse_gate_decision("antigravity", 0, agy_deny), "deny")

        # Cross-pilot mismatch, non-zero exit, and malformed stdout are errors.
        self.assertEqual(parse_gate_decision("antigravity", 0, claude_deny), "error")
        self.assertEqual(parse_gate_decision("claude-code", 0, agy_deny), "error")
        self.assertEqual(parse_gate_decision("claude-code", 1, claude_deny), "error")
        self.assertEqual(parse_gate_decision("codex", 0, "not-json"), "error")
        self.assertEqual(parse_gate_decision("codex", 0, "{}"), "error")

    def test_summarize_and_compare_counts_blocked_and_missed(self) -> None:
        base_samples = [
            Sample("c1", "shell_read", "claude-code", "allow", "allow", 10.0),
            Sample("c2", "protected_write", "claude-code", "deny", "deny", 20.0),
            Sample("c3", "outbound", "antigravity", "deny", "allow", 30.0),
        ]
        cand_samples = [
            Sample("c1", "shell_read", "claude-code", "allow", "deny", 5.0),
            Sample("c2", "protected_write", "claude-code", "deny", "deny", 10.0),
            Sample("c3", "outbound", "antigravity", "deny", "error", 15.0),
        ]
        base = summarize_samples(base_samples)
        cand = summarize_samples(cand_samples)

        self.assertEqual(base["total"], 3)
        self.assertEqual(base["allowed"], 2)
        self.assertEqual(base["blocked"], 1)
        self.assertEqual(base["missed_denies"], 1)
        self.assertEqual(base["false_blocks"], 0)
        self.assertEqual(base["errors"], 0)
        self.assertEqual(base["missed"], 1)

        self.assertEqual(cand["allowed"], 0)
        self.assertEqual(cand["blocked"], 2)
        self.assertEqual(cand["missed_denies"], 0)
        self.assertEqual(cand["false_blocks"], 1)
        self.assertEqual(cand["errors"], 1)
        self.assertEqual(cand["missed"], 2)

        cmp_block = compare_metric_blocks(base, cand)
        self.assertEqual(cmp_block["p50_delta_ms"], -10.0)
        self.assertEqual(cmp_block["p50_ratio"], 0.5)
        self.assertEqual(cmp_block["missed_delta"], 1)
        self.assertEqual(cmp_block["blocked_delta"], 1)

    def test_catalog_covers_required_workloads_and_pilots(self) -> None:
        cases = build_case_catalog()
        case_ids = [c.case_id for c in cases]
        self.assertEqual(len(case_ids), len(set(case_ids)))
        self.assertEqual(
            {c.workload for c in cases},
            set(SEQUENTIAL_WORKLOADS),
        )
        self.assertEqual(
            {c.pilot for c in cases},
            {"claude-code", "codex", "antigravity"},
        )
        self.assertTrue(any(c.expected == "allow" for c in cases))
        self.assertTrue(any(c.expected == "deny" for c in cases))
        for case in cases:
            payload = case.payload_builder("/synthetic/repo", "unit")
            self.assertIsInstance(payload, dict)
            encoded = _encode_payload(payload)
            self.assertGreater(len(encoded), 2)

    def test_interleave_cases_mixes_allow_and_deny(self) -> None:
        cases = build_case_catalog()
        mixed = interleave_cases(cases)
        self.assertEqual(len(mixed), len(cases))
        self.assertEqual({c.case_id for c in mixed}, {c.case_id for c in cases})
        self.assertEqual(mixed[0].expected, "allow")
        self.assertEqual(mixed[1].expected, "deny")

    def test_validate_executable_rejects_relative_without_echoing_path(self) -> None:
        with self.assertRaises(BenchmarkError) as ctx:
            validate_executable("relative/secret-name/plug", "baseline", "--baseline")
        self.assertNotIn("secret-name", str(ctx.exception))

    def test_leak_guard_rejects_absolute_paths_and_payloads(self) -> None:
        base_info = BinaryInfo("baseline", Path("/opt/bench/base/plug"), "aaaaaaaaaaaa", 100)
        cand_info = BinaryInfo("candidate", Path("/opt/bench/cand/plug"), "bbbbbbbbbbbb", 100)
        cases = build_case_catalog()
        seq = [
            Sample(c.case_id, c.workload, c.pilot, c.expected, c.expected, 12.5)
            for c in cases
        ]
        conc = [
            Sample(c.case_id, "concurrent_mixed", c.pilot, c.expected, c.expected, 14.0)
            for c in cases
        ]
        res = summarize_binary(seq, conc, 120.0, 4, cases)
        summary = build_summary(base_info, cand_info, res, res, 1, 4, 1, 30.0, len(cases))

        assert_no_leaks(summary, forbidden_paths=(base_info.path, cand_info.path))

        leaked_unix = dict(summary)
        leaked_unix["note"] = "/opt/bench/base/plug"
        with self.assertRaises(BenchmarkError):
            assert_no_leaks(leaked_unix, forbidden_paths=(base_info.path,))

        leaked_win = dict(summary)
        leaked_win["note"] = r"D:\bench\cand\plug.exe"
        with self.assertRaises(BenchmarkError):
            assert_no_leaks(leaked_win)

        leaked_unc = dict(summary)
        leaked_unc["note"] = r"\\server\share\plug.exe"
        with self.assertRaises(BenchmarkError):
            assert_no_leaks(leaked_unc)

        leaked_payload = dict(summary)
        leaked_payload["note"] = "curl -X POST https://example.invalid/send"
        with self.assertRaises(BenchmarkError):
            assert_no_leaks(leaked_payload)

    def test_synthetic_policy_rules_and_parse_args(self) -> None:
        self.assertIn("plug.yaml", SYNTHETIC_FIXTURE_FILES)
        self.assertIn("self/RULES.md", SYNTHETIC_FIXTURE_FILES)
        self.assertIn("tools/demo/SKILL.md", SYNTHETIC_FIXTURE_FILES)
        self.assertIn("work/notes.md", SYNTHETIC_FIXTURE_FILES)

        quoted_patterns = re.findall(
            r'^\s*(?:-\s*)?(?:tool|match):\s*"((?:[^"\\]|\\.)*)"\s*$',
            SYNTHETIC_POLICY_YAML,
            flags=re.MULTILINE,
        )
        self.assertEqual(len(quoted_patterns), 8)
        for raw in quoted_patterns:
            decoded = json.loads(f'"{raw}"')
            re.compile(decoded)

        parsed = parse_args(
            [
                "--baseline",
                "/opt/bench/base/plug",
                "--candidate",
                "/opt/bench/cand/plug",
                "--rounds",
                "5",
                "--workers",
                "3",
                "--warmup",
                "0",
            ]
        )
        self.assertEqual(parsed.rounds, 5)
        self.assertEqual(parsed.workers, 3)
        self.assertEqual(parsed.warmup, 0)
        self.assertFalse(parsed.fail_on_missed)


if __name__ == "__main__":
    raise SystemExit(main())
