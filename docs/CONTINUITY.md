# Continuity in a local workspace

Run `python -I -B extras/try_local.py <path-to-plug>` from the source tree for a disposable tour. The script creates a fictional project, records a correction, imports synthetic messages, exercises six directions in independent processes, checks a withdrawal, undoes the example change, then removes its temporary workspace. It requires Python 3.10 or later. It never installs a client, edits an existing project or exercises a signed-in account.

## Find the decision or the activity

- Start with `plug search "What did we decide about Birchbay?"`. A small set of explicit English and Chinese decision questions puts matching current records first. For certainty use `plug search Birchbay --kind record`. Current visibility alone does not imply approval. Check the chosen field, scope, date and correction in the source.
- A bare identifier crowded out by notes can reserve the last slot for a decision. The other slots keep their order. The next page restores the displaced hit first and can include a different decision. A progress query such as `plug search "Birchbay progress"` retains ordinary ranking.
- A possible revision and file end are separate evidence from the matched range. Up to two lines with correction cues are shown per visible record. They can be unrelated or hypothetical. Long single lines, ambiguous corrections and text without cues require reading the source. A date filter on current files cannot reconstruct earlier bytes.
- Keyword search works offline. Semantic search is optional. If the first results and `--view more` do not settle a question and local vectors are available, check `--mode vector` with and without `--view more`. Keep evidence from both methods. The displaced document in a crowded single-identifier search comes first on the extra pass. Nothing in this workflow starts a background indexer.

## Read the current shared version

Keep one Markdown body under project memory. Save only the relative key and last digest as a native hint. Run `plug memory --resolve limit.md`, then `plug memory --resolve limit.md --expect <sha256_lf>` on reuse. MCP clients can call `memory` with `key` and optional `expect`. Read the current body on a change. On an unavailable result or an error, discard the old hint. Check actual applicability before use. A caller must request the refresh. This cannot purge an existing conversation.

Use `plug memory --compare <local-directory> --details` to compare both copies and keep both intact. Opt in to generated project references with `plug memory --pointers`. Reindex to refresh search and the manifest. The resolver checks the source directly. Retired, archived, expired, withdrawn, superseded, candidate and pending memories do not supply current evidence. A valid ISO `expires` day is inclusive, using local time. Use `scope: turn` or `scope: session` for transient material that must stay out of current recall. The explicit history view is for investigation. The `--classify` option suggests a scope without writing or applying a preference. Quoted or ambiguous statements require a human reading.

## Resume or form an independent opinion

```text
plug catchup --pilot codex,claude-code --topic Birchbay --since 2h --json
plug catchup --topic Birchbay --blind
plug handoff open --topic Birchbay --focus "approval scope" --artifact design.md
plug handoff compare TICKET < independent-judgment.txt
```

The last example uses standard input. In PowerShell, pipe `Get-Content -Raw independent-judgment.txt` to `plug handoff compare TICKET`. Use UTF-8. Only pass your independent judgment and basis. Keep a copy if you need the original wording.

The window includes the lower bound and excludes `--before`. Use positive whole minutes, hours or days, an ISO date, a local timestamp or an RFC 3339 timestamp. Native archives store local wall time with millisecond precision. Repeated hours during a daylight-saving transition can be ambiguous. Matching uses a literal substring with ASCII case folding. A short choice, correction or withdrawal may link to a topic in up to four preceding owner messages from the same pilot and session. Quotes, unrelated messages and hidden sources break the chain. Such links are contextual hints. An earlier prompt can identify the subject without displaying the older text. A later final reply appears in its own time window, outside blind mode. Undated messages are excluded from bounded queries. Read its speaker and source. Never infer permission from an isolated letter.

Blind mode filters on the owner's messages. Start a fresh context to avoid already-seen opinions. The CLI can bind a review to a topic, project, focus (up to 240 Unicode characters), evidence and an optional ordinary project file up to 16 MiB. It asks Git for the local branch and commit, including packed references. An unborn branch has no commit. Pin the actual artifact whenever its identity matters. Set the environment variable `ENTRYPLUG_BLIND_TICKET` to the returned ticket only in the receiving process. Its command-line and MCP retrieval are then restricted to `catchup` without filters, which returns the assigned brief only. Start a fresh process for each review. Pipe the independent judgment to the comparison command. The comparison checks the project again after input closes, saves the judgment digest, and verifies the evidence once more before revealing it. A changed batch or reused receipt stops the comparison. Brief files under the private index directory include the filter and focus, never the peer transcripts or independent answer. Other processes retain ordinary search. This cannot scrub existing model context, disable filesystem reads or suppress independently registered tools. A short follow-up can be shown based on the preceding owner message, so verify its subject. A workflow cannot prevent someone with file access from reading other material.

## Recheck an experience after a change

Save a JSON file such as `checks.json` inside the project and run `plug review --recheck checks.json --context model-b`.

```json
{
  "context": "model-a",
  "cases": [
    {"id":"decision","query":"Birchbay","expect":"self/records/revision.md","review_on":"2030-01-31"},
    {"id":"no-answer","query":"unknownorchard","expect":null,"review_on":"2030-01-31"}
  ]
}
```

Use one explicit context label for the project, equipment or model version you are evaluating. Each check verifies the presence of an exact file in the first eight results or an empty result. Optional `scope` narrows retrieval. For a file check without a baseline, the first run reports `unverified` and returns `evidence_sha256`. Read the evidence and, if applicable, save that digest in the case as `expect_sha256`. The digest covers the whole UTF-8 Markdown file with CRLF normalized to LF. A changed digest, an incoming indexed amendment, inactive status, an expired review date, a changed label, a miss or a stale index asks for review (exit 1). A file hit alone cannot confirm a conclusion. A topic review does not reset the global review date. Clean checks exit 0. Invalid checks exit 2. The command never alters a rule, record or review clock. Compare old and new answers on the same cases. Retire an obsolete recommendation only after checking the underlying decision and obtaining approval.
