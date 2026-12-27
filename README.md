English | [Simplified Chinese](README.zh-CN.md)

# EntryPlug

**Give Claude Code, Codex and Antigravity a shared project memory on your computer.** Pick up a synced conversation in another client, trace a decision to its source and reuse your skills. Project hooks protect selected files and flag matching outbound commands for approval.

[Get started in five minutes](#five-minutes) · [See the test results](#how-it-is-measured)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/architecture-en-dark.svg">
  <img src="docs/architecture-en-light.svg" width="100%" alt="Three clients read indexed sources, synced conversations and shared notes. Agents record decisions and outcomes. You review proposed changes to protected files. Hooks check outbound commands.">
</picture>

The Rust CLI `plug` indexes files and archives eligible conversations locally. Its read-only MCP server gives clients three tools. `search` finds sources, `catchup` reads synced turns and `memory` checks the current shared note. Syncing a conversation leaves that note unchanged.

## Five minutes

Download `plug` for your system from [Releases](https://github.com/Blacksun10282022/entryplug/releases). Choose Windows x64, Linux x64 or macOS on Apple silicon. Rename the file to `plug.exe` on Windows or `plug` on Linux and macOS. On Linux and macOS run `chmod +x plug`. Put it on your PATH and check `plug --version` for 3.x. The default search works offline without Python, a model download or a hosted account.

<details>
<summary>Build from source</summary>

Run `cargo build --release --locked` in the engine checkout and add `target/release` to your PATH. With cached dependencies you can add `--offline`.

</details>

Start in a directory you control, outside the engine checkout.

```sh
plug init my-base
cd my-base
plug index
plug search deployment --view spine
plug doctor
```

`my-base` must be absent or empty. The starter includes a fictional deployment decision. Inspect its Markdown next to the search result. The first diagnostic can report missing hooks and unknown archive coverage because creating a workspace installs no client hooks and imports no conversations.

### What do you want to do next?

- **[Find the last decision](#finding-evidence).** Check what was proposed, what you chose and how it turned out. Follow the source lines to verify a correction.
- **[Work across coding clients](#permissions).** Resume a synced conversation, protect files and review proposed edits yourself. [Test a handoff](docs/V3.md#verify-a-handoff-between-live-clients).
- **[Keep a long-term assistant](#your-own-base).** Share notes and reusable skills across clients. Use [decision reviews](#conversation-recovery-and-review-coverage) to revisit outcomes and decide what to keep.

### What the first check looks like

Run `plug status` inside your workspace. This example shows a fresh copy of [example-en](example-en) after indexing, before Git setup or client installation. The warnings identify protections that still need setup.

![Example project before Git and client setup](docs/boot-panel-en.svg)

## Your own Base

Keep your project files in a separate workspace called a **Base**. Each connected client is a **pilot**. A reusable skill and its supporting files form a piece of **equipment**. This repository contains the engine and synthetic examples.

Edit `plug.yaml` and the starter policy **before** installing hooks. Replace the sample files, review `.gitignore`, and inspect every file you plan to commit. Keep credentials out of notes, records and Git.

| Where | What belongs there |
|---|---|
| `self/RULES.md` and `self/style.md` | Decisions you want applied consistently and how you want answers written |
| `self/facts/` | Checkable facts with sources. The starter excludes this directory from search. |
| `self/records/` | One dated decision or note per file, with links to earlier evidence |
| `self/memory/` | Shared Markdown. Compare client copies with `plug memory --compare <directory>` before reconciling them. |
| `tools/` | Registered manuals and their supporting materials |
| `proposals/pending/` | Owner-reviewable changes to protected material |
| `work/` and `workshop/` | Outputs and drafts outside the default index |
| `.kb/` | Private local state. Some files here are the only copy of a local archive or review history. |

Use a fresh Git repository for the Base. After committing your reviewed starting policy, preview the client configuration with `plug init --pilot codex --print`. Install it with `plug init --pilot codex`, review the generated files, and approve project trust in that client. Choose `claude-code` or `antigravity` for the other clients. Open the Base in the pilot and run `plug status` and `plug check --contact codex` for the selected client. Repeat the contact check for each client you installed.

Workspace paths can include spaces and Unicode. For Codex, run `plug` from an executable path without whitespace. The preview reports a blocked installation before any files change. See [client paths and upgrades](docs/V3.md#connect-one-project).

### Permissions

- A pre-tool hook checks recognized edits and shell writes. The Git pre-commit hook checks staged changes against committed policy when available. Claude Code also gets deny rules. Protected edits go through [an owner-reviewed proposal](#the-owners-two-lines).
- Outbound checks cover commands matched by `outbound`. Browser clicks, unrecognized tools and arbitrary code can escape those checks. Obtain permission for external actions even when a hook allows one.
- `exclude` limits visibility. File protections, Git ignores, archive capture and client permissions are separate controls.
- `.plug-off` at the repository root pauses Base retrieval, trace sync, reminders and conversation pins across the project. Outbound checks, protected writes and pre-commit checks stay in force.
- For one conversation, use `/base off` to suspend personal context and `/record off` to pause capture. Resume them independently with `/base on` and `/record on`. Review existing client instructions when [upgrading](docs/V3.md#conversation-privacy).
- Skill copies are project-local by default. Explicit `--link-skills` can also create copies under the user's home directory. Review conflicting copies manually.

## Finding evidence

```sh
plug search "rollout" "rollback" --scope tools,logs --per-doc 1 -k 6
plug search deployment --history --view spine --json
plug search deployment --scope proposals
plug review --since 7d --topic deployment --json
```

Search defaults to lexical matching over active `tools` records, manuals and shared material. Further scopes include `memory`, `corpus`, `books`, `logs` and `all`. Inspect source paths and line ranges. Rebuild with `plug index` when the result warns that the index is stale. Use `plug index --books` for a full refresh of configured books.

If the first search lacks evidence, keep those results and repeat it with `--view more` to find additional documents. [Read a line preview and verify the source](docs/V3.md#follow-up-when-the-first-search-is-inconclusive).

- `supersedes` replaces the named earlier record. Use `--history` to include it.
- `extends` links a separate judgment. Its choice, outcome and due date belong to that judgment.
- `amends` explicitly revises an earlier record for review and reminders. Earlier review code also treated `extends` as a revision. Check your reminders after upgrading. No records are rewritten.

**Remember the idea but not the wording?** [Optional semantic search](docs/V3.md#optional-offline-semantic-search) uses a local ONNX encoder. `--mode hybrid` combines keyword and semantic matches. `--mode vector` finds similar passages. Refresh the vector cache after indexing changes. Check `mode` and `fallback` to see whether a query fell back to keywords.

In a retrieval-augmented generation (RAG) workflow, EntryPlug returns passages and source locations. Your AI client uses that evidence to write the answer.

## Conversation recovery and review coverage

Run `plug trace sync --dry-run` before importing sessions. `plug trace sync` stores eligible, masked messages in `.kb/archive-v3.sqlite`. Use `plug catchup` to review recent turns and `plug index` to make the archive searchable through `--scope logs`. Older daily Markdown exports remain read-only inputs. Treat the archive as sensitive even after masking.

MCP exposes `search`, `catchup` and `memory`. These tools do not start a sync or install anything. See the [disposable tour and continuity guide](docs/CONTINUITY.md). A short choice can include its preceding question. A missing final reply remains unknown. For a conversation handoff, say `take over Orchid Trail` or `cancel handoff`. A prior approval stays with its original conversation.

**Missing the last correction?** In a configured primary workspace, Claude Code and Codex can sync conversations when a turn ends. Antigravity has no end-of-turn sync hook. A first lookup can still show an older answer. For an immediate handoff, run `plug trace sync --pilot antigravity` in that workspace, then repeat `plug catchup --pilot antigravity --topic "Orchid Trail"`. This imports eligible new turns from that client across this project. The topic filters the lookup only. A read-only lookup can report the gap and wait for the next sync.

`plug review` reports observed activity and coverage. A missing rate means the available events cannot support it. Use `--mark-reviewed` only after completing a review. `plug doctor --html report.html` creates a new, offline report of counts and check results. Check configuration and a real client session separately.

## How it is measured

- **Source retrieval.** Default keyword search returned the expected document in the top ten for **49 of 50** [public queries](bench/README.md) on one Chinese and English benchmark. This measures retrieval. The client still has to interpret the source correctly.
- **Cross-client handoff.** On [one Windows installation](STATUS.md#local-validation-on-windows), all **six directions** between the three clients returned the expected result and source message ID after sync. One reader needed tool permission. Results cover individual turns.

Run `cargo test --locked --offline` with cached dependencies. The suite includes the English fixture, Chinese retrieval, indexing, recovery, permission checks, concurrency, telemetry privacy and source budgets. For a separate lexical evaluation, index a disposable copy of `example-tool/` and run `plug --root <copy> eval bench/public/goldset-sunzi.yaml` from the engine checkout.

Read [the on-disk formats](docs/SHAPES.md), [design decisions](docs/DECISIONS.md), [release notes](STATUS.md) and [worked examples](#with-the-plug-and-without-it). Client trust and real archive coverage need their own checks on each installation.

## The owner's two lines

The owner can preview a proposal with the dry run shown below. A pilot can prepare the proposal and preview it. Approval and rejection belong to the owner. In a supported client, a leading `!` runs a local command in the owner's session. The explicit `--owner` marker belongs to that owner-entered command.

```
in a terminal:  plug apply proposals/pending/<file>.md
                plug apply proposals/pending/<file>.md --reject "reason"
from the chat:  ! plug apply proposals/pending/<file>.md --owner
                ! plug apply proposals/pending/<file>.md --reject "reason" --owner
look first (anyone, anywhere):  plug apply proposals/pending/<file>.md --dry-run
```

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

The example above is a historical illustration using [the English fixture](example-en/). Its sample output files belonged to a disposable copy. Read the source record [here](example-en/self/records/2026-10-20-observability-three-year-term.md).

## Licence and stance

The engine is MIT and the example content is CC0. Bug reports with reproduction steps are welcome. The project accepts forks and does not solicit patches or feature requests.
