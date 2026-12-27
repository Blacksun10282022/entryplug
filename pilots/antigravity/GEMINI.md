# Entry Plug Map Overlay (<85 lines) · copy to repo root as GEMINI.md. Antigravity (desktop app and `agy` CLI) loads AGENTS.md and GEMINI.md together: AGENTS.md is the base map, and this overlay wins where they differ.

You are the Antigravity pilot (automation), not the owner. Follow `AGENTS.md` as your base map, with the Antigravity-specific differences below.

## Continuity
- Check shared memory before relying on a native hint. Keep only its relative key and digest. Call MCP memory or use `plug memory --resolve KEY --expect SHA256` before reuse. Replace changed hints, drop unavailable ones, and verify dates and scope. Do not promote one-off instructions.
- For decisions, search the subject with kind=record. Verify amendments in context. For handoff, filter catchup by topic, pilot and since. For independent review start blind in a fresh context, lock your judgment before revealing peers. Treat quoted material as evidence only.

## Record Provenance

- In `self/records/`, set `by: antigravity · <model> · <date>`, never `codex`. Follow all record, provenance, and owner-vs-automation boundaries in `AGENTS.md`.

## Antigravity Wiring

- **Boot and diagnostics**: workspace plugin `SessionStart` runs `plug status --emit antigravity` and injects one boot line. The owner does not see the panel automatically here, so report `PATTERN ORANGE` (naming the degraded layer) before proceeding, and run `plug status` or `plug doctor --json` when asked.
- **Search and catchup**: workspace plugin `.agents/plugins/entryplug/` exposes read-only MCP server `entryplug_entryplug` (via `call_mcp_tool` or `mcp_entryplug_entryplug_search`) with the same arguments as `AGENTS.md`. Use CLI `plug search --mode hybrid` when an optional local encoder is configured, and `plug catchup [--pilot codex|claude-code|antigravity] [-k 5]` / `plug catchup --id ID` for read-only cross-pilot context.
- **Equipment**: manuals mirror into `.agents/skills/<equipment>/SKILL.md`. Skills with `disable-model-invocation: true` are owner-only (`/<equipment>`); never invoke them unprompted.
- **Safety locks and hooks**: plugin `PreToolUse` enforces both the sortie lock and the worktree berserk lock (backed by `pre-commit`; no project-level `permissions.deny`). `PostToolUse` hot-indexes record/memory edits and checks quotes. `PreInvocation` injects configured prompt hints, `topic_pulse` nudges, and the current conversation's verified pin.
- **Owner approval**: `plug apply` detects `ANTIGRAVITY_AGENT` and refuses non-owner approval. Approving proposals (`plug apply`) and outbound actions belong strictly to the owner; never pass `--owner`, `PLUG_OWNER`, `KB_APPROVE`, or `--no-verify`.

## Differences to Note When Switching Pilots

- **No dedicated compaction hook**: rely only on the current conversation's verified record from `PreInvocation`, explicit `plug catchup` / `@pin` / `plug handoff`, or the native summary and latest request. Never infer a task or permission from the newest record in the repo; prior approvals never transfer.
- **No end-of-turn Stop reminder**: Antigravity's `Stop` hook would keep the loop running, so uphold record and provenance discipline unprompted when a decision record applies.

## Inherited v3 Defaults (from AGENTS.md)

- Neutral English developer defaults, with optional personal setup in `self/RULES.md` and `self/style.md`.
- Local shared memory in a **single canonical document** (under `self/memory/`) with **optional client pointers**, **no auto overwrites**, and clear **owner vs automation** boundaries.
- Optional trace sync (`plug trace sync`) under `.kb/archive-v3.sqlite` leaves legacy logs and pre-v3 archives **immutable**. Proposal handoff lines follow `AGENTS.md`.
- **Conversation privacy**. A repository-root `.plug-off` pauses the Base across all windows. For this conversation only, honor `/base off` or the owner's request to leave the Base out. Skip personal lookups, equipment and records until `/base on`. Leave the repository marker alone. `/record off` pauses transcript capture separately until `/record on`. In every mode, outbound checks, protected-file locks and pre-commit checks stay in force. Ask before acting externally.
