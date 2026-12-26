English | [简体中文](README.zh-CN.md)

# entryplug · Entry Plug

## In plain words

EntryPlug is a governance layer for AI coding agents (Claude Code, Codex and Antigravity): a single pure-Rust CLI (`plug`) plus a read-only MCP server (zero Python or runtime dependencies). One person writes down their rules, facts and past decisions; the agent searches them over MCP and works from them. EntryPlug's job is to keep the agent from changing them, and from sending anything out in that person's name without asking first.

Both limits are enforced in code, not in the prompt:

- **Protected files.** A unified `PreToolUse` worktree lock (across Claude Code, Codex and Antigravity), Claude Code `permissions.deny`, and a Git `pre-commit` hook refuse edits and commits to the person's rules, facts, `plug.yaml` and approved tools. The agent writes a Unified Diff refit request instead; only the owner can apply it.
- **Outbound actions.** The same `PreToolUse` hook (`plug gate pretool`) refuses common outbound write commands (`git push`, `gh`, HTTP POST, mail, publish and send tools), verified in Claude Code, Codex and Antigravity. It is a tripwire, not a sandbox: code outside its list can still reach the network.
- **Observability.** Gate blocks, searches, and quote checks write to a rotating local journal; `plug review --otel` exports OpenTelemetry-compatible OTLP/JSON session traces alongside policy block rates, search latency, and citation grounding metrics.

Measured (details in [How it is measured](#how-it-is-measured)): release binary is **3.15 MiB** (3,700 production Rust LOC); retrieval recall@10 is **0.98** on the public 50-case gold set with zero external segmenter; the locks, gates, concurrency, and no-leak ratchets pass `cargo test --offline`. In a private blind benchmark, answers with EntryPlug were preferred on all six situations for each of four agent models (one judge, situations chosen by the author; caveats below).

The rest of this README uses the project's own vocabulary: the agent is the **pilot**, the person's notes are the **Base**, their tools are **Equipment**, and the two limits are the **berserk lock** and the **sortie lock**.

---

entryplug is the plug that lets a coding agent work from one person's written judgment without ever rewriting it. Three file shapes, one read-only search interface, two machine-enforced locks, one self-check. It does not judge, it does not orchestrate, and it does not learn on its own. An English example Base ships with it (`example-en/`: an engineering lead's rules and one piece of equipment for reviewing technical and vendor decisions), so the whole machine runs on your screen in five minutes; the acceptance suite and a reproducible retrieval benchmark run from the same clone. A Base can be written in English or in Chinese: every section name and marker the machine reads has both spellings. This is something I use myself. It is not a general-purpose product.

*Entryplug is the plug any pilot (Claude Code, Codex or Antigravity) inserts into one person's **Base** (rules, records, memory, facts) to fight with that person's **Equipment** (tools). The owner never pilots; the pilot never edits the Base. The pattern is called **Base and Equipment**.*

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/architecture-en-dark.svg">
  <img src="docs/architecture-en-light.svg" width="100%" alt="Architecture: the pilot (Claude Code, Codex or Antigravity) queries the pure-Rust machine, a read-only MCP index and search over the Base (rules, records, memory, facts) and the Equipment (manuals and dictionaries). A direct change to protected files is stopped by the berserk lock (PreToolUse worktree lock + deny + pre-commit). Records and Unified Diff refit requests go to the owner, the only one who approves and writes. Anything outward is stopped by the sortie lock (plug gate pretool).">
</picture>

Three things are measured, three separate ways, and never mixed into one number:

- Retrieval runs against a **public gold set** of 50 cases anyone can rerun: recall@10 is 0.98 (Chinese 0.96, English 1.00).
- Run `cargo test --locked --offline` for the gates, concurrency, recovery and privacy checks. Test each installed pilot separately with `plug check --contact <pilot>`.
- A **private blind benchmark** runs on the owner's own situations, registered as hashes: the equipped answer was the blind pick on all six situations for each of four different pilots (95% interval 0.61 to 1.00).

## What it does (all of it is in the machine; the content is never here)

| verb | what it does |
|---|---|
| `plug index [--full] [--books]` | walks the content repo in parallel (rayon), validates shapes, chunks, and indexes pure CJK 2-grams + lowercased ASCII into Schema v2 `.kb/state.sqlite` (contentless 2-column FTS5 with 20× title boost) and optional cold `.kb/books.sqlite`; writes the bounded Active-Heads `index.md` (<=50 KB) and each equipment's `playbooks/INDEX.md`, and mirrors manuals into pilot skill dirs |
| `plug search` / MCP `search` | strictly read-only (`SQLITE_OPEN_READ_ONLY`): multi-query round-robin merge, alias expansion, scopes (`tools` · `corpus` · `books` · `logs` · `memory` · `all`), Active Heads default (`--history` shows superseded records), `--view compact\|spine`, date/series/tool/kind filters. **No reranking**: reading the window and weighing it is the pilot's job. Never writes on MCP; surfaces staleness ahead of hits |
| `plug status [--emit] [--json]` | boot self-check across 7 layers (index, Base, AT-Field, berserk lock, sortie lock with exact matcher audit, Worktree vs `HEAD`, equipment bay) plus `.plug-off`, `Records due`, and `Review due`. Exits nonzero only when the index itself is unusable |
| `plug check [--no-numbers] [--no-expire]` | Checks shapes, quotes, rule IDs, maps and clean tracked equipment checks. Add `--no-numbers` to preserve the numbers page and its contact history, and `--no-expire` to leave old proposals in place. Run `plug check --contact <pilot>` separately to record its four checks. |
| `plug handoff <receipt> <relative-record-path>` | Resolves a pending takeover in the receiving conversation. The receipt is single-use. Prior approvals stay in the original conversation. |
| `plug apply <proposal>` | owner-only approval: verifies `base` short hash, applies ```diff Unified Diff (or full-text for `base: new`, or `retire`), rolls back on any introduced ERROR or commit failure, commits with `--only`, re-indexes, and auto-syncs installed pilot wiring when `plug.yaml` changes |
| `plug gate <subcommand>` | built-in native hooks (`pretool`, `posttool`, `prompt`, `precommit`, `precompact`, `stop`): unified worktree berserk + sortie locks, concurrent WAL hot-indexing + blind commitment + fast quote verification, cross-pilot prompt hints & `topic_pulse` |
| `plug trace sync` | incrementally extracts Claude Code / Codex / Antigravity JSONL transcripts (workspace-filtered, secret/PEM/card/ID masked, >2000-char pastes offloaded) into `logs/` searchable via `scope=logs` |
| `plug review [--since] [--topic] [--json] [--otel]` | aggregates due decisions, hot `topic_pulse` topics, zero-hit searches, and quote/gate anomalies into an owner-reviewed digest with Loop B observability metrics (gate block rate & P95 latency, search P50/P95 & zero-hit rate, citation grounding rate, per-pilot breakdown); `--otel` exports OpenTelemetry OTLP/JSON spans grouped by session `traceId` (`--mark-reviewed` resets counters) |
| `plug eval` / `plug hash` | gold-set recall@10 (YAML or Markdown tables; zero Chinese recall is an ERROR) and local git-blob 8-char short hash |
| `plug init --pilot claude-code\|codex\|antigravity\|both\|all` | idempotently wires `pre-commit`, Claude `.claude/settings.json` + `.mcp.json`, Codex `.codex/hooks.json` + `.codex/config.toml`, Antigravity `.agents/plugins/entryplug/`, embedded maps (when absent), skill mirrors, and `work/` + `workshop/` |

Two prohibitions are enforced by built-in native hooks (`plug gate`), not by prompting.

The **berserk lock** (do not change the rules or the equipment, do not build new equipment; write a Unified Diff refit request instead) is enforced at three points: a unified `PreToolUse` worktree lock (`plug gate pretool`, covering file-edit tools, shell writes, and `.kb/hooks/**` across Claude Code, Codex, and Antigravity), Claude Code `permissions.deny`, and a git `pre-commit` hook (`plug gate precommit`). It reads the protection policy from `git show HEAD:plug.yaml`, so widening `unprotected:` in the working tree and leaving it unstaged buys nothing (audit 2026-09-07, X-01); with no `plug.yaml` in `HEAD` it falls back to the working tree and says so on stderr. Hard is not airtight: `--no-verify` and `KB_APPROVE=1` are the two documented ways round it, both leave a trace, and both are the owner's to use.

The **sortie lock** (nothing goes out in the owner's name; ask first) runs inside the same `plug gate pretool` hook, one list shared by Claude Code, Codex, and Antigravity. It is a tripwire for the common outbound write commands, not a sandbox: reads pass (curl/wget without a write method, WebFetch, reading mail), the listed write forms are refused (curl/wget with a write method or upload, PowerShell -Method Post/-Body, Python requests.post/httpx/smtplib, ssh/scp/sendmail, git push, gh, Artifact, MCP send/reply/forward/submit/pay/publish), and anything outside the list is not seen by it: arbitrary code that writes to the network, and browser clicks (audit 2026-09-07, X-02). A rule may carry an `except` pattern: the rule stands down only when the whole command matches it from first character to last (the gate anchors it, so nothing rides along), and each such pass is logged as `sortie_except` (D102). The decision is one JSON line on stdout from a process that exits 0 (`hookSpecificOutput.permissionDecision: "deny"` on Claude/Codex, `{"decision": "deny", "reason": …}` on Antigravity; D65, D88). Codex's own `approval_policy` and `sandbox_mode` sit on top as a second layer; `plug check --contact codex` prints both. Antigravity's shell tools (`run_command`, `send_command_input`, `manage_task(send_input)`) and MCP calls (`call_mcp_tool` / `mcp_*`) are normalised in `src/pilots/mod.rs`. Plus a compaction pin (`plug gate precompact`) and a once-per-session Stop-hook record reminder (`plug gate stop`) on Claude Code and Codex.

## Why this exists

A widely used tool of the same kind, with 13,000 stars, silently returned nothing for every Chinese query for three and a half months. That is why zero Chinese recall is an ERROR here, not a warning, and why `plug eval` exits nonzero the moment it sees one.

A full review on 2026-09-02 found eight defects that a green test suite and a green acceptance script had both walked past. Every one of them was in the locks' real strength. The sortie lock never saw the PowerShell tool. Pre-commit could not read a Chinese file name under git's default `quotePath`, so it left those files silently unprotected. Two environment variables could redirect what pre-commit inspected. Each fix landed with a test that fails on the old code (D65 to D72), and each was re-verified the next day in live sessions of both pilots.

The machine was then cut, not grown. The boot panel left the model's context and went to the owner's screen. Pre-commit was reduced to refusing and nothing else. The index learned to rebuild itself on read. The record reminder was made to nudge once per session (D73 to D79).

An outside audit on 2026-09-07 read both repos without write access and found two ways past the locks. Pre-commit took its protection policy from the working tree, so an uncommitted line under `unprotected:` could clear a path for a commit that did not carry that line. And the sortie lock is a list of command spellings: a plain `requests.post(...)`, inside a Bash call the hook did match, was never seen. Both were fixed the same day, each with a test that fails on the old code, and the suite went from 127 tests to 134. Most of the audit's own fix plan was declined: primary keys, migration jobs, cross-product matrices and sign-off workflows for a tool one person uses. What the audit was worth beyond the two holes is the wording. Several claims here were wider than the code, and they now say what the code does.

A blind judge once wrote a complete, confident verdict from the file names alone, because its file-reading tool had been denied. That is where one rule comes from: a verdict is void unless it cites two specifics you can locate in the text (`docs/BENCH.md`).

## Five minutes

```
git clone https://github.com/Blacksun10282022/entryplug.git && cd entryplug
cargo build --release       # produces target/release/plug(.exe), ~3 MB, zero runtime deps
plug --root example-en index --full
plug --root example-en status
plug --root example-en search "lock-in"
plug --root example-en check
plug --root example-en apply proposals/pending/j4-termination-clause.md --dry-run
cargo test --offline        # acceptance on both examples, gates/concurrency/diffs, LOC, no-leak & English-only ratchets
```

`plug` here is `target/release/plug` (`plug.exe` on Windows); put that directory on your PATH or type the path.

`example-en/` is a small synthetic Base: an engineering lead's rules (`self/RULES.md`), checkable facts, two past decisions, and one piece of equipment, `adr`, that reviews a technical or vendor decision before it is made. `index` builds the search index; `status` prints the boot panel; `search "lock-in"` reaches the dictionary entry through an alias; `check` validates every shape and reports 0 errors; `apply … --dry-run` prints the rule change a pilot has proposed and the owner has not yet approved. Two things in that output are the machine telling the truth about a repo nobody has wired yet: `status` shows the two locks as not installed, and `check` warns that four hooks have never fired. `plug init` in a content repo of your own is what arms them.

`plug search` covers the dictionary, the playbooks and the records by default; the corpus needs `--scope corpus` (`scope=corpus` over MCP). With no hits the last line reads `showing 0/0`; with no index it says so and exits 1.

That is the machine running on the example. To run it on your own judgment, build your own Base (next section). Integration templates are in `pilots/claude-code/`, `pilots/codex/` and `pilots/antigravity/`, the native gates in `src/gates/mod.rs`, the shapes in `docs/SHAPES.md`, and every call made along the way in `docs/DECISIONS.md`.

## Your own Base

entryplug is the machine: clone it once and keep your own material out of it. Your Base is a separate git repository of your own, shaped like `example-en/`. Work **from inside that repository**: open Claude Code, Codex or Antigravity there, not in `entryplug/`, because the deny rules only bind a session whose project root is the content repo, and Antigravity finds its plugin only by walking up from where it was started.

```
mkdir my-unit && cd my-unit && git init
cp <entryplug>/example-en/plug.yaml .       # then set tools: [] and your language:, keep the outbound: block
mkdir -p self/facts self/records proposals/pending
# write self/RULES.md, self/style.md and one file in self/facts/ (see below), then:
git add -A && git commit -m "Base: first rules"
plug init --pilot claude-code               # or codex, antigravity, both (the first two) or all: installs the two locks
git add -A && git commit -m "plug init"
plug index && plug status                   # the panel should end with SYNC RATE 100.0%
plug check --contact claude-code            # four steps, all OK
claude                                      # or codex, or agy / the Antigravity app on this folder; always started here
```

Order matters. Settle `plug.yaml` and write the first rules **before** `plug init`. After it, `self/RULES.md`, `self/facts/`, `plug.yaml` and every piece of equipment registered in it are locked: the pilot cannot edit them, and a commit that touches them is refused. From then on a change is a refit request the pilot writes into `proposals/pending/`, and you approve it with `plug apply` (see [The owner's two lines](#the-owners-two-lines)). Keep the `outbound:` block you copied: without it the sortie lock has nothing to match.

### What goes in it

- **`self/RULES.md`**: five to ten decisions you keep making again. Two tiers work well, as in the example: hard lines (the pilot stops and names the conflict; it cannot overrule them) and judgment rules (it may disagree, naming the rule and why, and you decide). One rule per line, `- J1 · statement [YYYY-MM · source]`. The file opens with `model: … reviewed: YYYY-MM-DD` and ends with a `## Retired` section, where a rule goes when it retires instead of being deleted. The machine reads three markers: `review by YYYY-MM` on a rule line (due for a second look from the next month on), `expires YYYY-MM-DD` in a section title (the whole section lapses after that day), and `Retired` in a section title. The full format, with the Chinese spelling of every marker and section name, is in `docs/SHAPES.md`.
- **`self/facts/`**: what is true and checkable about your situation (dates, numbers, constraints), each with its source. Not opinions.
- **`self/style.md`**: how answers should read: language, length, what to leave out.
- **`self/records/`**: leave it empty. The pilot writes the flight log as you work, and new rules come out of it.
- **`tools/`**: no equipment on day one. When the same kind of question keeps coming back, build one in `workshop/` on the pattern of `example-en/tools/adr/`, then register it with a refit request.

### Building it with your pilot

Most people will let the pilot do the typing. Do it in the new, empty folder, before `plug init`, and keep the rules yours:

```
Set up an entryplug content repo in this folder, using <entryplug>/docs/SHAPES.md and
<entryplug>/example-en/ as the reference. Copy plug.yaml from the example, set tools: [] and
language: English, keep the outbound: block. Create self/RULES.md with the header and two tiers but
no rules, plus self/style.md, self/facts/ and self/records/. Then interview me, one question at a
time, about decisions I keep making again, and write my answers as rules in my words. Do not invent
rules. Show me RULES.md before you commit. Do not run plug init.
```

A Base the model wrote on its own holds the model's judgment, not yours; the locks only protect what you put in.

### Updating an install after the machine changes

`plug init` is idempotent, but it writes the maps (`CLAUDE.md` / `AGENTS.md` / `GEMINI.md`) **only when they are absent**, because they are meant to be edited after install. The consequence worth knowing: when a template is corrected here, repos installed earlier keep the old text. Generated files (hooks, deny rules, `.mcp.json`, the manual mirror) are refreshed by re-running `plug init`; the maps are not. So after upgrading the machine, re-run `plug init` for the pilots you use (`--pilot all` for all three), then diff your maps against `pilots/claude-code/CLAUDE.md`, `pilots/codex/AGENTS.md` and `pilots/antigravity/GEMINI.md` and copy over anything that changed. `plug check` mechanically catches the one stale claim that misleads a pilot about its own limits (code `map_claim`); everything else is on the diff.

## Conversation recovery and review coverage

A confirmed record creation links that revision to the current conversation. A change to an unrelated existing record leaves the link alone. Codex and Claude Code verify the link again after compaction. Antigravity uses its own conversation ID before each invocation, including when several conversations share a parent. An old shared pin, a turn ID alone, a missing record or a changed file cannot supply the next task. Keep using the client's summary in those cases. No approval transfers with a record.

In the receiving window, say `take over Orchid Trail` or `resume Orchid Trail`. A single active record with a matching topic or a full phrase in its filename binds immediately. The Chinese form also accepts a source pilot. The incoming pilot checks colloquial references against records and logs, asking one short question if several branches fit. The local helper rechecks the chosen path, author and any candidate revisions before it saves the link. A prior approval never carries over. Say `cancel handoff` to release the link.

You can still send `@pin self/records/<filename>.md` or `@pin clear` as a standalone message. Handed-off records take priority over automatic links from paired pre- and post-write events. Inactive pins expire after 30 days.

`plug review --since 7d` starts at local midnight seven dates ago. The text and JSON reports show the retained interval, known gaps, unreadable rows, and last completed review. Counts in an incomplete report describe observed events only. The live journal still uses `telemetry.jsonl`. The reader also accepts its legacy `.1` file and dated archives. Writers close a segment at a day change or 5 MiB and keep the current day and 30 prior dates subject to a 100 MiB cap. `last-review.json` survives journal expiry. Only `--mark-reviewed` records a new completion.

## Boot panel

`plug status` is the boot self-check. It is a panel of measured facts: the index is really queried and timed. It is never the rules and never a search result.

![boot panel](docs/boot-panel-en.svg)

The panel above is the English example as it ships, before `plug init`. The self-check finds the index, the Base, the worktree, and the equipment bay healthy (`[OK]`) and the locks not installed (`[NG]`), and names what to run (`plug init --pilot all`). The panel reports whatever it actually finds: `plug init` in a content repo arms the berserk lock, and the sortie lock arms per pilot once that pilot has trusted the hooks. Reporting orange until those locks are armed is the self-check doing its job.

`plug init` wires the panel into SessionStart. By hand it is:

```json
{ "hooks": { "SessionStart": [ { "matcher": "startup|resume|clear",
  "hooks": [ { "type": "command",
    "command": "\"<path-to-plug>\" --root \"<content-repo>\" status --emit", "timeout": 30 } ] } ] } }
```

`--emit` shows the panel on the owner's screen (`systemMessage`) and hands the pilot one verdict line as `additionalContext` (D74). `AGENTS.md` tells Codex-style pilots to run `plug status` first thing instead. Antigravity's SessionStart has its own shape, so its plugin calls `status --emit antigravity`: the verdict line is the injected system message, and the panel rides in the message's `renderInfo.markdown`, which neither the app nor `agy` displays (their UI does not show injected system messages), so on that side the owner runs `plug status` when he wants the panel (D89).

A record may carry `due: YYYY-MM-DD`, the day its judgment is to be settled. From that day the panel adds one `[--] Records due` line naming the oldest such record and how many more there are, and that line rides along with the pilot's verdict line until `outcome` is filled. It is a to-do for the owner, not a broken layer: it is not counted in the sync rate and never turns the verdict orange (D86).

## With the plug and without it

Below is one pair: the same message answered twice by the same model, Claude Fable 5.2 (`claude-fable-5-2`), on 2026-12-05. Once it was the pilot of a fresh copy of `example-en/` with the `adr` equipment installed; once it was the bare model, handed the message and nothing else. Each arm ran once and is printed whole, unedited. There is no score attached. Read the two and see the difference yourself.

> Our managed Postgres vendor just offered 38% off if we commit to three years, and the quote expires Friday. We've been with them five months, month to month, with no incidents. Finance wants the saving for next year's cost target. Should I sign?

<details>
<summary>A. With the plug (the adr equipment)</summary>

No. Not three years, and not by Friday. Ask them for a 12-month price instead.

**Why**

- **J4.** No term over 12 months in the first year with a vendor, and you are five months in (since 2026-07-01). I agree with it here. [my reading] No incident in five months means you have not seen how they handle one, and for a database that is what you are buying.
- **J2.** No exit cost is written down anywhere I can see, so I started one in `work/adr/2026-12-05-postgres-exit-cost.md`. At the $2,400/month you pay (2026-11):
  - Saving over the term: $32,832 ($912/month). The vendor's 38%, if it comes off today's price and holds for 36 months.
  - Spend committed: $53,568 (36 × $1,488).
  - Exit cost today: $0 committed, plus a migration and an egress price nobody has sized.

  [my reading] With no way out, that beats month to month only if you are still there in month 23. Leave in month 18 and you still owe $26,784.
- **October.** `records/2026-10-20-observability-three-year-term.md` is the same shape of offer. Verdict: 12 months. You signed 24 months with no termination clause. Outcome: unclear. It saves $660 a month, and the per-host price change in month two cannot be escaped.
- **Finance.** The 2027 target is about $1,650/month (15% off about $11,000/month, 2026-11). The 38% is 55% of it. [my reading] A 12-month term signed this month ends December 2027. Its whole saving lands in the target year. Its renewal lands when J4 is up for review and P1 expires.

**Strongest counter**

$10,944 a year is over half the target in one signature. Postgres is the piece you are least likely to leave. [my reading] It is also one of the easier ones to move, so the lock is money, not technology. Stay 23 months and three years wins. A 12-month counter may come back far below 38%. If they refuse everything, waiting out the first year costs $6,384 in savings not taken (7 × $912).

**What would change this**

A written right to end for convenience at a capped fee, with unit prices locked for the 36 months. Then I judge it again, probably yes. J4's wording would still say no; setting it aside is your call. A price lock alone does not change it. Time does: after 2027-07-01, with one bad month handled well.

**Next step**

Say this to the vendor. Nothing has been sent; the draft is in `work/adr/2026-12-05-postgres-vendor-reply-draft.md`.

> We don't sign terms over 12 months in our first year with a vendor, so I can't take 36 months by Friday. Please send me your 12-month price in writing. On the 36-month quote I need three answers in writing: the fee to end it for convenience, whether unit prices are fixed for the whole term, and what the 38% is taken off. Can you hold the quote until I have those?

If the offer is still there next week, the deadline was a tactic.

[what I did not look up] The quote itself (what the 38% is taken off, any price lock, the cost of leaving early); their 12-month and egress prices; the engineer-weeks a move takes; your own alerts for the five months (the facts row cites their status page); whether a DPA with them is signed (B1).

Which way, or neither? Hold at 12 months: you send the note today or Monday, and I set their price against the 38% and the target when it arrives, ready for Finance. Or go past J4 again for the 38%: I cut the note down to the exit fee and the price lock, and an engineer times an off-peak dump and restore of the 310 GB (2026-11) before Friday, so the exit cost holds a measured number when you decide.

</details>

<details>
<summary>B. Without the plug (the bare model)</summary>

No, not this offer as it stands, and don't let Friday decide it. Go back to the vendor this week with a counter instead.

Why not the three-year as written:

- **Term:** Finance needs a saving next year, and the vendor is asking for three. A one-year term would also produce a saving, at a smaller discount. The extra two years are the vendor's ask, and they carry the risk.
- **Track record:** Five months with no incidents means you haven't yet seen how they handle one. You also haven't seen a major-version upgrade, a restore under pressure, or a price change. The contract would run seven times as long as your whole history with them.
- **Arithmetic:** This assumes flat usage and the discount applying to your whole bill.
  - Three years at 62% of today's price adds up to about 22 months of today's bill, so the deal only wins if you would have stayed past month 22 anyway.
  - If you have to leave at month 12, you still owe roughly 15 months' worth for a database you no longer use.
  - If you let the quote lapse and the same offer comes back next quarter, the delay costs about one month's bill.
- **Deadline:** The Friday date is most likely set by their sales calendar, not by anything about the price. I'd expect this offer, or one close to it, to be available again. That is my read of how these deals usually go, not something I can promise.

What I'd ask for before Friday:

1. A one-year commitment, and the discount that comes with it.
2. Failing that, the three-year at 38% with a way out. That means a right to terminate at month 12, even if you repay part of the discount, or a right to step the commitment down each year.

Whichever term you sign, I'd want four things in the contract:

- The commitment expressed as spend and sized on today's usage, not on a growth forecast or specific instance sizes, with the discounted rate applying to anything above it.
- Annual billing, not three years prepaid.
- The rate fixed as a price, not as a percentage off a list price they can change.
- A penalty-free exit if they repeatedly miss the SLA.

When you go back to Finance, give them both numbers: the saving next year, and the non-cancellable obligation, which is 1.86 times your current annual bill at flat usage. They asked for the first and should knowingly accept the second.

If the vendor won't move on term or exit, the decision comes down to one question: would you still be on this vendor, at this size or larger, two years from now even without the discount? If you can say yes with confidence and those four terms are in the contract, signing the three-year is defensible. If you can't, stay month to month and let Friday pass.

</details>

How the pair was produced: two Claude Code subagents at maximum effort (the model id and `effort: max` are read from both transcripts). The equipped pilot worked in a copy of `example-en/` after `plug init --pilot claude-code`, with the equipment line of its map filled in, and reached the index through `plug search` on the command line, the same engine the MCP tool calls. Before answering it read the rules, the facts, both records, the manual, the dictionary and the playbooks, wrote its decision record, and filed one refit request; `plug check` on that copy afterwards reports 0 errors. The record, the request and the two files it names under `work/adr/` stayed in that copy and are not shipped; the October record it cites is `example-en/self/records/2026-10-20-observability-three-year-term.md`. The bare model was told it had no tools and used none.

What it cost: the equipped answer took 55 tool calls, 18 minutes and about 111k output tokens (and about 4.5M cached input tokens re-read along the way); the bare one took no tool calls, a little over 2 minutes and about 13k output tokens. Those 18 minutes are the whole job above, not the wait for a reply: a cold read of the Base, four files written, and `plug check` run.

## How it is measured

Three things, three ways, never one number.

| measure | result | reproduce | as of |
|---|---|---|---|
| C0–C4 acceptance, v2 gates, concurrency, the English example & ratchets | 25/25 Rust tests PASS, 0 warnings | `cargo test --offline` | 2026-12-18 |
| release binary / production LOC | 3.15 MiB (`<=4.0 MB`) · 3,700 LOC (`<=3,700`) | `cargo build --release --offline` | 2026-12-18 |
| gold-set recall@10 | 0.98 (Chinese 0.96, English 1.00), n=50 | `plug --root example-tool eval bench/public/goldset-sunzi.yaml` | 2026-12-05 |

The gold set runs on `example-tool/`, a Sunzi content repo in Chinese kept as a test fixture: it is what holds the dependency-free CJK 2-gram + English search at 0.98 recall@10 across both languages. `tests/integration.rs` holds that recall at a floor of 0.96, asserts that Chinese recall is never zero, and runs the English example as shipped before breaking a copy of it once per English section name and marker; `tests/ratchets_and_noleak.rs` enforces the 3,400 LOC core limit and a 3,700 LOC total including conversation recovery, the journal, and their shared atomic IO, forbidden symbols, public-repo no-leak checks, and that this page and `example-en/` stay free of CJK text.

The private blind benchmark runs on the owner's own situations, which never enter this repo; only a registered case-file hash, and then a proportion with its interval, may be published (`bench/registry.md`). These are the rows where the blind pick went to the equipped answer on all six situations:

| equipment | pilot | judge | blind pick | 95% interval |
|---|---|---|---|---|
| A, a reading manual | Fable 5.1 | Fable 5.1 | 6/6 | 0.61 to 1.00 |
| A | Opus 5 | Fable 5.1 | 6/6 | 0.61 to 1.00 |
| A | GPT-5.6 | Fable 5.1 | 6/6 | 0.61 to 1.00 |
| A | GPT-6-astra | Fable 5.1 | 6/6 | 0.61 to 1.00 |
| B, a screening manual | Fable 5.1 | Fable 5.1 | 6/6 | 0.61 to 1.00 |
| B | GPT-6-astra | Fable 5.1 | 6/6 | 0.61 to 1.00 |
| B | Opus 5 | GPT-5.6 | 6/6 | 0.61 to 1.00 |
| B | GPT-5.6 | GPT-6-astra (reads the owner's materials) | 6/6 | 0.61 to 1.00 |

Read a `6/6` as what it counts: the pairs one named judge preferred in one run, over six situations the manual's own author chose and reused across versions of it. Under the stricter judge that reads the owner's cited materials, the newest version of manual A passes on three pilots and misses the pass line on the fourth, and every row dated 2026-09-05 was written after its run rather than before it. `bench/registry.md` carries both notes; `docs/BENCH.md` carries the pass line.

Every other row, including the judge that reads the owner's cited materials and docks facts it cannot open, is in `bench/registry.md`. No LLM-judge quality score is published here: what leaves the repo is a registered proportion with its interval, never a judge's number and never a total. Measured per answer, the equipped reply costs 3 to 17 times the bare one; the per-case cost table stays in the content repo's workshop.

## The owner's two lines

A pilot may write a refit request; only the owner may approve one. Every proposal file ends with the same block the pilot pastes into the reply:

```
in a terminal:  plug apply proposals/pending/<file>.md
                plug apply proposals/pending/<file>.md --reject "reason"
from the chat:  ! plug apply proposals/pending/<file>.md --owner
                ! plug apply proposals/pending/<file>.md --reject "reason" --owner
look first (anyone, anywhere):  plug apply proposals/pending/<file>.md --dry-run
```

Why two forms: inside Claude Code or Codex the `!` prefix runs the command in the owner's own session, but that session is the same environment the pilot runs in, so `plug apply` cannot tell an owner keystroke from an agent tool call and refuses on the agent markers. The chat form therefore carries `--owner` (`PLUG_OWNER=1` works too); in a real terminal no marker is set and no flag is needed. `--dry-run` is open to anyone, anywhere. A pilot passing `--owner` is exactly the broken promise that setting `KB_APPROVE` by hand would be, and, like that one, the real backstop is pre-commit. The guard lives in `src/cmd/apply.rs`.

## Two cards

### In the content repo, without the plug

Some days the Base is beside the point and you want the plain model. Either put a file called **`.plug-off`** at the repo root, or just say so ("leave the Base out of this one").

- What turns off: the sortie lock, the compaction pin and the Stop-hook record reminder all pass straight through. No Base lookups, no playbook directory, no record nagging.
- What does **not** turn off: the berserk lock (`PreToolUse` worktree lock, deny rules and pre-commit). Protected files stay protected whether or not the plug is in. Nothing about `.plug-off` lets anyone edit `self/RULES.md`.
- `plug status` reports whether it is there, so you never wonder which mode you are in. Delete the file to plug back in.

### Outside the content repo, with the plug

You want one piece of equipment while working somewhere else entirely, another project or a scratch directory.

```
plug --root <content-repo> init --pilot claude-code --link-skills
```

That copies every `tools/*/SKILL.md` into the user-level skills directory (`~/.claude/skills/<equipment>/`, `~/.agents/skills/<equipment>/` for Codex, `~/.gemini/config/skills/<equipment>/` for Antigravity; override with `pilots.<name>.user_skills` in plug.yaml), stamping in the content repo's absolute path. It is a manual trigger and it registers no user-level MCP server: outside the content repo you get the manual, not the Base.

- Products default to `<content-repo>/work/<equipment>/`. If a copy is wanted where you are working, write the copy and note the master path in it.
- The Base is not loaded out here, and the manual says so: the equipment states that instead of inventing the owner's rules.
- Equipment you would rather the model never reached for on its own gets `disable-model-invocation: true` in its SKILL.md frontmatter; that rides along into the user-level copy and into Codex's `openai.yaml`, and Antigravity reads the same line itself (the owner calls it with `/<equipment>`).

## Layout

```
src/          main · config · util · domain/ (shapes · tokenize · entries · diff · quotes)
              · store/ (sqlite schema v2 · index · search · telemetry)
              · pilots/ (claude-code · codex · antigravity · trace) · gates/ · cmd/
pilots/       embedded CLAUDE.md · AGENTS.md · GEMINI.md · Codex openai.yaml template
example-en/   the English example content repo: one engineering lead's Base and one equipment, adr (CC0)
example-tool/ the retrieval fixture: a Sunzi content repo in Chinese that holds the dependency-free CJK 2-gram + English
              search at 0.98 recall@10 and exercises quote anchoring (corpus public domain, everything else CC0)
tests/        integration.rs (C0-C4 + v2 acceptance, the English example) · ratchets_and_noleak.rs (LOC + hygiene)
bench/        the benchmark input format · a public mini gold set · the private benchmark registry
docs/         DECISIONS · SHAPES · BENCH
```

Dependencies: none at runtime — one statically linked Rust binary (`plug` / `plug.exe`, bundled SQLite 3 + FTS5) plus `git` on PATH. Build with Rust (`cargo build --release`).

## What it does not do

No model training, no LLM scoring of judgments, no total score; no agent runtime, rule engine or matcher; no LLM extraction on the way in; no scheduled jobs and no unattended LLM tasks; no plugin marketplace, no multi-user, no cloud sync, no web viewer.

## Licence and stance

The machine is MIT, the example content CC0. **Open source, not open contribution** (SQLite's phrasing): bug reports with reproduction steps are welcome, feature requests are not, forks are fine, there is no roadmap. Tags are cut only when the automated acceptance suite passes in full; the last verification is in `STATUS.md`.
