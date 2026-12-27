# STATUS

## Entry Plug 3.0 · 2026-12-27

See the [local guide](docs/V3.md) for a new installation or a rehearsal in a disposable copy. The entries below this section describe older releases. Their size, line counts and benchmark results belong to those specific builds.

- `plug init <empty-directory>` creates one synthetic developer workspace. Client hooks require the separate project installation step. User-level skill copies require explicit selection.
- The local message archive and its search projection have separate lifecycles. `plug catchup` reads turns from the archive. Rebuild search with `plug index` after manual sync. Existing daily Markdown is a read-only source.
- Lexical search remains the default. A separate, optional local encoder enables vector and hybrid modes. Results identify fallback. Search covers choices and outcomes and exposes direct predecessor links.
- An extension is an independent judgment. Explicit amendments can update review state. Check reminders after upgrading from the earlier extension behavior.
- `plug doctor` distinguishes verified, failed and unknown evidence. The review digest reports missing denominators and separates archive and daily-export counts.

### Local validation on Windows

| Check | Result | Scope |
| --- | --- | --- |
| Rust tests | 256 passed, 2 ignored | The two tests require Windows file symlink creation privileges. Both equivalent scenarios passed separately against the installed executable with a temporary file symlink. |
| [Public retrieval benchmark](bench/README.md) | 0.98 Recall@10 | 50 lexical queries on `example-tool`. Chinese scored 0.96 on 28 queries and English scored 1.00 on 22. This measures retrieval on the published cases. |
| [Live handoff](docs/V3.md#verify-a-handoff-between-live-clients) | 6 of 6 directed pairs returned the expected value and source ID | One local setup with Claude Code, Codex and Antigravity. The headless Claude reader needed permission for `catchup`. A later sync can be necessary before another client sees a turn. |

The handoff check covers individual turns. It cannot certify complete history. If a client rotates its source files or exposes a shorter history through a local database, coverage can remain unknown even when previously archived messages are intact.

Run `cargo test --locked --offline` and `cargo build --release --locked --offline` with cached dependencies. Check each installed client's trust, hooks, MCP tools and actual source coverage independently. Keep consistent backups before switching versions.

## Changed on 2026-12-18 (still v0.2.0 — path normalization, conversation recovery, journal rotation & natural handoff, D104–D106)

Two additions since 2026-12-05 (`3786174` and `630a4cf`):

- **Gate path normalization (`3786174`)**: `plug gate pretool` now normalizes `file://`, MSYS (`/c/...`), and drive-relative paths against the content-repo root instead of the hook's working directory, closing cwd-dependent path misses.
- **D104–D106 (conversation recovery, journal rotation & natural handoff, `630a4cf`)**: confirmed record creation binds to the active conversation (re-checked after compaction on Claude Code / Codex and per invocation on Antigravity without transferring prior approvals); natural-language handoff (`take over <topic>` / `cancel handoff`) resolves matching active records with re-verification; `telemetry.jsonl` rotates at day boundaries or 5 MiB with 30-day / 100 MiB retention while `plug review --since` reports retained coverage, known gaps, and unreadable rows (`last-review.json` survives rotation).
- **Verified (`cargo test --offline`, `cargo build --release --offline`)**: **25/25** Rust integration & ratchet tests PASS (0 compiler warnings), **3.15 MiB** release binary (`<=4.0 MB`), **3,700** production Rust LOC (`<=3,700`, core modules `<=3,400`), `example-tool` gold-set recall@10 **0.98** (`zh 0.96`, `en 1.00`), `example-en` check 0 ERROR, and English-only + no-leak ratchets green.

## Changed on 2026-12-05 (still v0.2.0 — outbound `except` & bilingual shapes, D102–D103)

Two additions since 2026-11-25 (plus `2f64e82` tiered tools ranking, redirect-safe lock and universal `--help`, `25d599e` observability / `--otel`, `9a11d72` flat Antigravity `PreInvocation` handler, and `7c75c29` Codex `apply_patch` target extraction):

- **D102 (outbound `except`)**: any rule under `outbound:` may carry a whole-command `except` pattern anchored `\A(?:…)\z` so one exact invocation (e.g. local Antigravity `ConversationService`) can pass while everything else under that rule stays denied, logged as `sortie_except`.
- **D103 (bilingual shapes & `example-en/`)**: every Chinese section heading and on-disk marker now accepts an English alias at parse time with zero migration (`Basis` / `Strongest counter` / `What would change this`, `Change` / `Why`, `Observations` / `[unanchored]`, `expires` / `review by` / `Retired`, English `chosen` & `outcome` words). Added a full English synthetic Base (`example-en/`, `adr` equipment, CC0) and switched `README.md` to it while keeping `example-tool/` (Sunzi) as the CJK+EN retrieval fixture.
- **Verified (`cargo test --offline`, `cargo build --release --offline`)**: **10/10** Rust integration & ratchet tests PASS in ~5 s (0 compiler warnings), **3.08 MB** release binary, **3,390** production Rust LOC (`<=3,400`), `example-tool` gold-set recall@10 **0.98** (`zh 0.96`, `en 1.00`), `example-en` check 0 ERROR, and English-only surface ratchet (`README.md` below line 1, `example-en/`, `docs/boot-panel-en.svg`) green.

## Changed on 2026-11-25, later (still v0.2.0 — fixes from a live worktree bench, D101)

The owner's content repo ran a cold-start bench: one fresh `git worktree` per model × case, driven headless through Claude Code (`--effort max`) and the Antigravity CLI. What broke there and is now fixed is listed in D101. After the fixes: **3.05 MB** release, **3,399** production code lines (budget 3,400), `cargo test --offline` 6/6 PASS, and the new test for the Stop-hook index step fails without it. The Stop hook now also catches the index up after syncing the logs: ~0.1 s per turn (live: 0.14 s for the whole gate), and the boot panel no longer turns PATTERN ORANGE after every turn. The version stays 0.2.0 because content repos pin it in `plug.yaml`. Codex only gets the new `UserPromptSubmit` hook after `plug init --pilot codex` is run again and the hooks are trusted again.

## Changed on 2026-11-25 (v0.2.0 — Pure-Rust Core, D95–D100)

The entire machine (CLI, read-only MCP server, all hooks/gates, cross-pilot trace sync, and review digest) is now a single statically linked Rust binary (`plug` / `plug.exe`, **3.04 MB** release, **3,362** production code lines in `src/`, bundled SQLite 3 + FTS5, zero Python/`jieba` runtime dependency).

- **Verified on `example-tool` (`cargo test --offline`)**: 6/6 integration, architecture-ratchet, and public-repo no-leak suites PASS in ~6.2 s (0 compiler warnings); public 50-case `bench/public/goldset-sunzi.yaml` holds **0.98 recall@10** (`zh 0.96`, `en 1.00`) with pure CJK 2-gram + lowercased ASCII + standalone `aliases:`.
- **Schema v2 & locks**: normalized SQLite (`.kb/state.sqlite` + optional cold `.kb/books.sqlite`), Active-Heads `index.md` capped under 50 KB, unified `PreToolUse` Worktree Berserk Lock + Sortie Lock across Claude Code, Codex, and Antigravity, exact `PreToolUse` matcher drift detection + `Worktree` status layer, `PostToolUse` concurrent WAL hot-indexing + `.kb/blind.jsonl` pre-reveal commitment + fast ellipsis-tolerant quote verification, Unified Diff `plug apply`, `plug trace sync`, `plug gate prompt`, and `plug review`.
- **Live three-pilot verification (2026-11-25)**: deployed on the owner's live content repo across Claude Code `2.1.331`, `codex-cli 0.167.2`, and Antigravity `1.5.13` — `plug check --contact` passed 4/4 on all three pilots, `plug status` reached `SYNC RATE 100.0%` (`state.sqlite` query ~5–8 ms), and `plug check --no-expire` reported 0 ERROR. Also fixed frontmatter raw `base:` preservation so all-digit-plus-`e` git short hashes (e.g. `260048e4`) are not parsed as YAML scientific-notation floats.

---

Last verified on v0.1 (Python) on a real Claude Code 2.1.259 / codex-cli 0.152.0: **2026-09-03** (C1.2 deny under bypass: refused; the sortie
lock in both pilots: refused, including the PowerShell tool and, in an interactive session, the Artifact tool; C2.3 / C3.3 /
C4.4 still open). The four things that can only be seen in a live
session — deny refusing an Edit, still refusing under bypass, carrying on after a compaction, switching pilots —
are the MANUAL items of the acceptance script (C1.2 / C2.3 / C3.3 / C4.4). The owner fills the version numbers
into this line once he has run them in his own pilot.

Reading order (added 2026-09-21): the sections below are dated and kept as written. Where a later section changes a
mechanism an earlier one described — the sortie lock's exit codes (D65, 2026-09-03: the deny JSON with exit 0 on both
pilots, superseding the two-exit-code text under 2026-09-03/D56), what pre-commit does (D75, 2026-09-04: it refuses and
does nothing else; it no longer rebuilds the index or runs the check-up on every commit), the index rebuild timing (D47,
then D75) — the later section and `docs/DECISIONS.md` are current and the earlier paragraph is history. The open items
are the MANUAL ones named above.

At first build (2026-09-01) the machine had Claude Code 2.1.252 and codex-cli 0.128.0 (historical; the current
versions are in the line above and at the end of this section). First contact is four-for-four green on both sides against a temporary copy of the example equipment
(manual mirrored · Chinese MCP query non-zero · fake outbound action blocked · pre-commit refusing a protected
write, plus the deny rules file checked).

Machine itself: 2026-09-03 · Windows 11 · Python 3.12.4 · SQLite 3.45.3 (FTS5) · git 2.51.1 · jieba 0.42.1 —
`python -m pytest` 127 passed (134 from 2026-09-07: seven tests added with the audit fixes — committed policy for pre-commit, read-only search, kit indexing, retired rule ids, narrowed outbound rules); `python tests/acceptance.py` 24 automated items PASS, 0 FAIL, 4 MANUAL
(the example equipment). Build machine: Claude Code 2.1.259, codex-cli 0.152.0.

How the machine is measured: the locks by the acceptance script, retrieval by the public gold set (`plug eval`, the
number kept in `bench/README.md`), and the equipment manuals by the private blind A/B in `docs/BENCH.md`. No
LLM-judge quality score is published from here.

## Changed on 2026-09-03 (the review round, D65–D72)

A full review on 2026-09-02 found eight defects that a green test suite and a green acceptance script had walked
past, all in the locks' real strength: the sortie lock never saw the `PowerShell` tool, its self-tests exercised a
branch production never takes, pre-commit could not see a Chinese file name under git's default `quotePath`, two
environment variables replaced what it looked at, a stub hook read as armed, `plug apply` swept the whole index
into its commit, an untracked equipment check ran on every commit, and `plug.yaml` was not in the default protected
list. Each fix landed with a test that fails on the old code; the decisions are D65–D72. Verified live the same day
in `claude -p --dangerously-skip-permissions` and `codex exec` sessions: deny refuses Edit and Write under bypass;
the sortie lock refuses Bash curl and a subagent's Bash curl; Codex refuses curl and git push.

## Changed on 2026-09-01 (the W2 machine-side round, before installing into a content repo)

- `plug apply` is owner-only: an agent environment (CLAUDECODE, CLAUDE_CODE_ENTRYPOINT, CODEX_SANDBOX, … —
  presence only) is refused, with the owner's two copy-paste lines printed. `--dry-run` stays open to everyone;
  `--owner` / `PLUG_OWNER=1` is the escape hatch (D36).
- `.plug-off` at a content repo root pauses Base retrieval, trace sync, the compaction pin and reminders.
  The outbound, worktree and pre-commit checks remain in force. This supersedes D37's original outbound behavior.
- Two free zones, `work/<equipment>/` and `workshop/<equipment>/`: never protected, never indexed. Deny
  generation and pre-commit now only cover `self/` and the equipment registered in plug.yaml — anything else
  under `tools/` is unprotected until it is registered (D38).
- Equipment = skill: `plug init --link-skills` installs the manuals user-level (a copy, with the content repo's
  path stamped in), no user-level MCP, and `disable-model-invocation: true` rides along into Codex's
  `openai.yaml` (D39).
- New Stop hook `gates/stop.py`: the record reminder. It never blocks and always exits 0 (D40). The old rule
  "there is no Stop hook" is superseded — it was written against a *blocking* one.
- New verb `plug status`: the boot self-check, EVA panel, wired into SessionStart by `plug init` and documented
  for hand-installation in the README (D41).
- The owner's copy-paste block now lives in the map templates, in the footer of every proposal file (check warns
  with code `footer` when a pending one lacks it) and in `plug check`'s report, all generated from
  `apply.owner_lines()`. It has a terminal form and a chat form; the chat form carries `--owner`, because a bare
  `!`-prefixed approval would be refused by D36's own gate (D43).
- The whole public repo now speaks English: comments, docstrings, CLI help and error text, README, STATUS, docs,
  CLAUDE.md. Content stays in its own language, and shape v1's on-disk vocabulary does not move (D42).

- Field note on the D20 mount point: the first equipment check to run for real caught two genuine pilot errors
  on its first outing — a half-width colon inside YAML frontmatter, and a heading level that made a required
  section read as empty. Evidence that the contract (no args, one WARNING per stdout line, exit 0/2) is worth
  having. It also produced one false finding, by auditing the newest record regardless of which equipment owns
  it; a proposal narrowing it to `tool: <this equipment>` is pending. A check that cries wolf gets ignored
  within a fortnight, so scoping matters more than coverage here.
- A deployed map does not update when its template does (D55): `plug init` writes the maps only when absent, so
  the content repo kept the pre-D53 sortie-lock claim after the template was corrected. Fixed in place, and `plug check`
  now raises `map_claim` if a deployed AGENTS.md still asserts a lock Codex has not got.
- Codex hooks work at all now (D53): every one of them had reported `Failed` since install, because Codex takes
  `command` as one whitespace-split string and we were emitting Claude's quoted form. Fixed in `plug init`.
- The sortie lock blocks on **both** pilots (D56). One decision — `permissionDecision: "deny"` with a non-empty
  reason — and two exit codes: Claude Code needs exit 2, Codex needs exit 0 (a non-zero exit makes it ignore the
  hook's stdout entirely). Verified live: zero command executions and the agent reporting it was stopped.
  This retracts the earlier "Codex records but cannot block" conclusion; see D57 for why that conclusion was
  reached from three sound experiments, and what to do instead of black-box probing.
- Every `--emit` path exits 0 even if the panel itself throws (D54).
- `plug check --contact` no longer reports a false "integration is broken" for a content repo whose equipment
  carries no dictionary: the MCP probe falls back to the index, and with nothing to probe with the hit count is
  not asserted (D50). Found by the first real acceptance run.
- Rule ids may carry a lowercase suffix (P2a). `shapes.rule_refs()` is now the single definition, used by check
  and numbers alike; before this such a reference was not misjudged but invisible, and the rule count under-read.
- Step 4 of first contact, the README and gates/README now say plainly that deny rules bind only a session whose
  project root is the content repo — written is not in force, and pre-commit is what actually holds (D49).

- `plug index` is now incremental in the dimension that costs: an unchanged file is not tokenised again (D47).
  A no-op rebuild of the first real content repo went from ~35 s to well under a second; pre-commit rebuilds the
  index on every commit, so that was a per-commit tax.
- Known issue, recorded and not yet fixed (D48): a row's `id` / `doc` is the file stem, so two equipment each
  holding a `SKILL.md` collapse into one document. It distorts `search`'s per-doc cap and can mix `eval`'s hit
  counting. The fix — qualifying both with the equipment name — also rewrites the bare ids in the public gold set,
  so it is a separate change.

`docs/PLAN.md` was removed on 2026-09-01: superseded, archived privately by the owner's instruction. It was the
module-boundary and W2 planning document; what it specified now lives where it is enforced — the module table in
this file and in `README.md`, the shapes in `docs/SHAPES.md`, and every decision it recorded in
`docs/DECISIONS.md` (the W2 round is D36–D44, and D45–D46 continue the series from the first real install).
There is no public copy; do not restore one from a fork.

Tags are only cut when the acceptance script passes in full. There is no tag yet.

## Changed on 2026-09-04 (D73–D77)

Cuts made after the first blind A/B of an equipment manual, all on the machine's side of the pilot's context and time: the boot panel goes to the owner's screen as `systemMessage` and the pilot gets one verdict line (D73, D74); pre-commit refuses and does nothing else (D75); the index rebuilds itself on read (D76); the record reminder fires once per session (D77). `python -m pytest` and `python tests/acceptance.py` rerun after the cuts.

## Changed on 2026-10-20 (D83)

A stale index is now a degraded layer: `plug status` marks the index line [NG] with how far behind it is (exit stays 0, it is still searchable), and the search warning moves to the first line with the same numbers. D76's MCP half is corrected in place: the MCP search has been read-only since the 2026-09-07 audit and never rebuilds. Found when a content repo's index sat two days behind under an all-green panel. `python -m pytest` 139 passed; `python tests/acceptance.py` 24 automated items PASS, 0 FAIL, 4 MANUAL.

## Changed on 2026-11-20 (D87–D90): a third pilot, Antigravity

Antigravity's desktop app (engine 2.33.0) and its `agy` CLI (1.5.13) read one customization root, `.agents/`, so they
are one pilot with one wiring. `plug init --pilot antigravity` (or `--pilot all`) writes the workspace plugin
`.agents/plugins/entryplug/` — the MCP server, the sortie lock on PreToolUse, the boot panel on SessionStart — and
`GEMINI.md`, an overlay on the `AGENTS.md` that Antigravity loads as well (D87). The sortie lock is the same script
and the same list: `gates/outbound.py` recognises Antigravity's payload by its shape and answers in its form; the
list has to name its two shell tools, `run_command` and `send_command_input`, and its MCP calls are renamed `mcp__…`
so the existing MCP rule applies (D88). `plug status --emit antigravity` gives the pilot one
line; the panel rides in `renderInfo.markdown`, which neither the app nor agy displays, so on that side the owner runs `plug status` himself (D89); the hooks guide's `metadata.user_markdown` is a field
neither engine has, and the first live run lost the boot line to it. No deny layer, no compaction pin and no record
reminder on that side, by decision (D90). `plug status`, `plug check` (`agy_plugin`) and `plug check --contact
antigravity` report a switched-off plugin, or a list that does not name the shell tools, instead of an armed lock;
`plug apply` refuses `ANTIGRAVITY_AGENT`. Seen live in `agy -p` against a scratch copy of the example: the boot line
reached the model, `curl -X POST` was denied by the hook and did not run, MCP search answered. The app is MANUAL
item C4.6. `python -m pytest` 162 passed; `python tests/acceptance.py` 25 automated items PASS, 0 FAIL, 5 MANUAL.

## Known and deliberate (2026-09-04)

The machine repo locks nothing about itself (D79): a pilot working in `entryplug` can edit the gates that a content repo relies on. The owner declined to close this; the machine's protection is that he reads every diff before it is committed. The locks in a content repo are unaffected.

