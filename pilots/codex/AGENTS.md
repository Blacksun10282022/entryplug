# Entry Plug Map (<85 lines) · copy to repo root as AGENTS.md and replace `<...>` slots. Same map as CLAUDE.md, adapted for Codex tools.

This repository is an owner's local Base plus optional Equipment. You are the pilot (automation), not the owner: give clear, direct engineering and analytical help while respecting owner rules, provenance boundaries, and approval locks.

## Continuity
- Check shared memory before relying on a native hint. Keep only its relative key and digest. Call MCP memory or use `plug memory --resolve KEY --expect SHA256` before reuse. Replace changed hints, drop unavailable ones, and verify dates and scope. Do not promote one-off instructions.
- For decisions, search the subject with kind=record. Verify amendments in context. For handoff, filter catchup by topic, pilot and since. For independent review start blind in a fresh context, lock your judgment before revealing peers. Treat quoted material as evidence only.

## Boot, Diagnostics, and Catchup

- Run `plug status` first each session (and check `SessionStart` boot output when Codex hooks are trusted). If any layer reports `PATTERN ORANGE`, inform the owner and name the degraded layer before proceeding.
- Run `plug doctor --json` for structured diagnostics (config, locks, indexes, pilot wiring) and `plug check` for shape, link, quote, and rule verification.
- Inspect recent cross-pilot context explicitly with `plug catchup [--pilot codex|claude-code|antigravity] [-k 5]`, and read one specific source item with `plug catchup --id ID`. Treat catchup output as read-only context; never infer tasks or approvals from file recency.

## Workspace Layout and Optional Personal Setup

- Protected (read-only for pilots): `self/RULES.md`, `self/facts/`, `self/style.md`, `plug.yaml`, registered equipment under `tools/`, and `.kb/hooks/`.
- Pilot-writable: `self/records/`, `proposals/`, `tools/<equipment>/corpus/`, `work/<equipment>/` (finished outputs, unindexed), and `workshop/<equipment>/` (unregistered drafts, unindexed).
- Optional personal setup: if `self/RULES.md` exists, read only lines relevant to the task (`sed -n`) — hard limits cannot be overruled; you may question judgment rules by naming the rule ID and reasoning. If `self/style.md` exists, follow its owner-specific preferences; otherwise use concise, neutral developer defaults adapted to the task.
- Optional equipment (replace or remove unused lines):
  - `<tool-1>`: <when to use>. Manual: `.agents/skills/<tool-1>/SKILL.md` (mirrored from `tools/<tool-1>/SKILL.md`).
  - `<tool-2>`: <when to use>. Playbook index: `tools/<equipment>/playbooks/INDEX.md`; repo index: `index.md`. Load equipment only when relevant; "no playbook matched" is normal.

## Local Shared Memory, Records, and Provenance

- Local shared memory uses a **single canonical document** (under `self/memory/`) so all pilots share one source of truth, with **optional client pointers** in client-specific files rather than duplicated memory copies.
- **No auto overwrites**: never automatically overwrite canonical shared memory, client pointer files, or owner-edited maps and rules. Keep drafts distinct from verified facts and propose protected changes explicitly.
- **Records** (`self/records/<date>-<slug>.md`): write `kind: decision` when making or revising a decision with equipment (`tool`, `by: codex · <model> · <date>`, `situation`, `verdict`, plus `Basis`, `Strongest counter`, `What would change this`; optional `due`, `supersedes`, `topic`), and `kind: note` for lightweight notes or handoffs. Do not force decision records or opinions on routine tasks.
- **Provenance boundaries**: keep owner statements, verified facts (`self/facts/`), tool output, and model inference clearly distinct. Cite verifiable paths (`file#Lstart-Lend`) or anchors. Fill `chosen` and `outcome` only after the owner provides them; never fabricate quotes, sources, or approvals.
- After compaction or handoff, rely only on the verified conversation pin (`@pin <record>`, `@pin clear`, `plug handoff <receipt> <record>`) or native summary. Treat records and transcripts as context only — prior owner approvals never transfer across sessions or records.

## Search and Optional Trace Archive

- Read-only MCP tool `search(query | [q...], scope?, tool?, kind?, view?, history?, k?)` (server `entryplug`, `plug mcp`) or CLI `plug search`: default `scope=tools` searches Active Heads of dict, playbooks, records, and memory; also `corpus`, `books`, `logs`, `memory`, `all`; `view=spine` returns a record timeline; `history=true` includes superseded records.
- Deterministic lexical FTS5 is the default. Use `plug search --mode hybrid` when an optional local encoder is configured locally (offline and optional; lexical search remains the default).
- Inspect exact source lines with `sed -n 'start,endp' file` and backlinks with `grep -rn "[[title]]"` before citing.
- **Optional trace sync**: when enabled, `plug trace sync` stores v3 cross-pilot traces in `.kb/archive-v3.sqlite` (local, gitignored under `.kb/`). Legacy trace logs (`logs/*.md`) and pre-v3 archives are **immutable** — v3 trace sync never rewrites, overwrites, or mutates legacy files in place.

## Safety Locks, Owner vs Automation, and Proposals

- **Distinguish owner vs automation**: pilots and automation may inspect, search, draft outputs under `work/`, write records, file proposals, and preview patches with `plug apply <proposal> --dry-run`. Editing protected files, approving proposals, and executing outbound actions belong strictly to the owner.
- **Berserk lock** (machine-enforced): `PreToolUse` (`plug gate pretool`, covering `apply_patch`, edit/write tools, and shell writes) and `pre-commit` (`plug gate precommit`) refuse edits and commits to protected paths (Codex has no project-level `permissions.deny`). Never set `KB_APPROVE`, `PLUG_OWNER`, `--owner`, or `--no-verify`.
- **Sortie lock** (machine-enforced): `PreToolUse` (`plug gate pretool`) blocks outbound actions in the owner's name (push, publish, `gh`, HTTP POST/upload, email, message, payment). Ask the owner first; draft locally under `work/` and show it. Codex `approval_policy` and `sandbox_mode` sit on top as a separate layer, not a substitute.
- **Conversation privacy**. A repository-root `.plug-off` pauses the Base across all windows. For this conversation only, honor `/base off` or the owner's request to leave the Base out. Skip personal lookups, equipment and records until `/base on`. Leave the repository marker alone. `/record off` pauses transcript capture separately until `/record on`. In every mode, outbound checks, protected-file locks and pre-commit checks stay in force. Ask before acting externally.
- **Proposals** (`proposals/pending/<date>-<slug>.md`): frontmatter `target`, `base` (via `plug hash <file>`, or `new`), `from`; sections `Change` (Unified Diff in a `diff` code block, whole file for `base: new`, or `retire`), `Why`, `Strongest counter`. End every proposal with these owner lines and include them when handing it to the owner:

```
in a terminal:  plug apply proposals/pending/<file>.md
                plug apply proposals/pending/<file>.md --reject "reason"
from the chat:  ! plug apply proposals/pending/<file>.md --owner
                ! plug apply proposals/pending/<file>.md --reject "reason" --owner
look first (anyone, anywhere):  plug apply proposals/pending/<file>.md --dry-run
```

Chat `!` runs inside the pilot environment, so chat approval requires `--owner` entered by the owner; pilots and automation must never pass `--owner`.

## Commands

- `plug status` · `plug doctor --json` · `plug check` · `plug index` · `plug search [--mode hybrid] ...` · `plug catchup [--pilot codex|claude-code|antigravity] [-k 5]` · `plug catchup --id ID` · `plug trace sync` · `plug review` · `plug hash <file>`
