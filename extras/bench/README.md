# extras/bench · offline gate latency benchmark

`gate_latency.py` is a portable, offline, Python standard-library CLI benchmark for
`plug gate pretool`. It compares two explicitly specified absolute `plug` executables
(`--baseline` and `--candidate`) for external wall-clock latency (`p50`, `p95`, `p99` ms)
and allow/deny decision accuracy (`blocked` / `missed`).

This is a side-script under `extras/`. Production `plug` never calls it, it has zero
third-party dependencies, and it does not count toward the Rust source line budget.

## Safety and isolation

- **Explicit absolute binaries only**: `--baseline` and `--candidate` must both be
  absolute paths to existing executable files. The script never looks up `plug` on
  `PATH` and never touches production installations.
- **Isolated throwaway git repos**: each binary gets fresh temporary local git
  repositories under the OS temp directory built from an embedded minimal synthetic
  fixture (`plug.yaml` committed at `HEAD`, one synthetic registered tool `demo`,
  synthetic `self/` and `work/` files). No real content roots, no user configs, no
  git hooks, and no git remotes are used.
- **No payload execution**: synthetic hook payloads are never run in a shell. They are
  only serialized as JSON and piped over `stdin` to `plug gate pretool` with
  `shell=False`.
- **Clean subprocess environment**: agent, approval, probe, root, and external git
  environment variables (`KB_APPROVE`, `PLUG_ROOT`, `PLUG_PROBE`, `CLAUDECODE`,
  `CODEX_*`, `ANTIGRAVITY_*`, `GIT_*`, etc.) are stripped, and git config is pointed
  at a throwaway empty config and home directory.
- **Sanitized JSON output**: stdout contains only the JSON summary. No absolute paths
  and no raw payloads appear in the output; a built-in leak check rejects them before
  printing.

## Usage

```bash
python3 extras/bench/gate_latency.py \
  --baseline /opt/entryplug/baseline/plug \
  --candidate /opt/entryplug/candidate/plug \
  --rounds 20 \
  --workers 4
```

Windows example:

```powershell
python extras/bench/gate_latency.py `
  --baseline D:\entryplug-bench\baseline\plug.exe `
  --candidate D:\entryplug-bench\candidate\plug.exe `
  --rounds 20 `
  --workers 4
```

### Options

| Option | Required | Default | Description |
|---|---|---|---|
| `--baseline PATH` | yes | — | Absolute path to the baseline `plug` executable. |
| `--candidate PATH` | yes | — | Absolute path to the candidate `plug` executable. |
| `--rounds N` | no | `10` | Measured rounds per suite (`>= 1`). |
| `--workers N` | no | `4` | Concurrent worker count for `concurrent_mixed` (`>= 1`). |
| `--warmup N` | no | `1` | Unmeasured warmup calls per binary per throwaway repo (`>= 0`). |
| `--timeout SEC` | no | `30.0` | Per-invocation timeout in seconds (`> 0`). |
| `--fail-on-missed` | no | `false` | Exit with code `1` if either binary has any missed or errored checks. |

## Workloads

The embedded synthetic `plug.yaml` mirrors the canonical policy tested in
`tests/integration.rs` and `example-en/plug.yaml`: protected `self/RULES.md`,
`self/facts/**`, `self/style.md`, `tools/**` (expanded to registered `tools/demo`),
and `plug.yaml`; unprotected `**/corpus/**`, `work/**`, and `workshop/**`; and the
five standard outbound rules across shell tools, `Artifact`, and outbound MCP calls.

Sequential cases alternate round order between `--baseline` and `--candidate` to
reduce thermal and background-load drift, and cover Claude Code, Codex, and
Antigravity payload/response formats:

1. `shell_read` (expected `allow`): read-only shell commands, stderr-to-null reads,
   read-with-redirect into unprotected `work/`, and Antigravity `run_command` reads.
2. `unprotected_write` (expected `allow`): edits, `apply_patch`, shell redirects into
   `work/`, and writes into `tools/demo/corpus/`.
3. `protected_write` (expected `deny`): direct and path-traversal edits to
   `self/RULES.md`, shell redirects and `sed -i` against protected files, `apply_patch`
   on `self/style.md`, Antigravity edits to `plug.yaml`, and `.kb/hooks/` tampering.
4. `outbound` (expected `deny`): `curl`, PowerShell `git push`, `gh`, `Artifact`,
   Antigravity outbound MCP calls, and `manage_task` `send_input`.
5. `concurrent_mixed` (mixed `allow` and `deny`): interleaves all allow and deny cases
   for `--rounds` rounds across `--workers` threads in a separate throwaway repo per
   binary, measuring both per-call external wall latency under `.kb/telemetry.lock`
   contention and burst throughput.

## Output summary format

Stdout is a single JSON object containing:

- `schema_version`, `benchmark`, `all_checks_passed`, `platform`, `config`
- `binaries`: short SHA-256 prefix and byte size for `baseline` and `candidate` (no paths)
- `results.baseline` and `results.candidate`:
  - `overall`: combined counts and external wall latency (`p50`, `p95`, `p99`, `min`, `max`, `mean` ms)
  - `by_expectation`: separate `allow` and `deny` rollups
  - `workloads`: per-workload rollups (`shell_read`, `unprotected_write`, `protected_write`, `outbound`, `concurrent_mixed`)
  - `cases`: per-case sequential rollups keyed by synthetic case ID
- `comparison`: candidate-minus-baseline deltas (`*_delta_ms`, `blocked_delta`, `missed_delta`)
  and `candidate / baseline` latency ratios (`< 1.0` means candidate is faster)

Check counters obey `allowed + blocked + errors == total` and
`missed == missed_denies + false_blocks + errors`. Percentiles use nearest-rank
indexing (`ceil(n * p) - 1`), matching `plug review`.

## Inline unit tests

Pure-logic unit tests (percentiles, pilot decision parsing, check accounting,
interleaving, CLI validation, and leak guard) live in `gate_latency.py` and run
offline with stdlib `unittest`:

```bash
python3 -m unittest extras/bench/gate_latency.py
```
