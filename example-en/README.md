# example-en · the English example Base

A small synthetic content repo to try entryplug on: one engineering lead's Base (`self/`) and one piece of
equipment, `adr`, which reviews a technical or vendor decision before it is made. Everything in it is invented
and CC0 (`LICENSE-CC0`). From the machine repo's root:

```
plug --root example-en index --full
plug --root example-en status
plug --root example-en search "lock-in"
plug --root example-en check
plug --root example-en apply proposals/pending/j4-termination-clause.md --dry-run
```

| path | what it is |
|---|---|
| `plug.yaml` | the one config file: equipment, the outbound list, what is protected |
| `self/RULES.md` | the owner's rules: hard lines, judgment rules, a plan that expires, a retired rule |
| `self/facts/stack.md` · `self/style.md` | checkable facts with their month and source · how answers should read |
| `self/records/` | two past decisions, each with `Basis` / `Strongest counter` / `What would change this` |
| `tools/adr/` | the equipment: `SKILL.md` (the manual), two dictionary entries, two playbooks |
| `proposals/pending/` | one refit request: a Unified Diff against `self/RULES.md`, waiting for the owner |
| `index.md` · `tools/adr/playbooks/INDEX.md` · `self/numbers.md` | written by `plug index` and `plug check`, not by hand |

Three things worth knowing:

- Before `plug init` the status panel reports the two locks as not installed and `plug check` warns that four
  hooks have never fired. That is the self-check telling the truth about a repo nobody has wired yet. Copy this
  folder somewhere of its own, `git init`, commit, run `plug init --pilot claude-code`, and the panel reads
  `SYNC RATE 100.0%` (Codex and Antigravity also want their hooks trusted once; `plug init` says how).
- The pending refit request has no date in its file name, on purpose. `plug check` moves a pending request to
  `rejected/` once it is 30 days old, counting from the date its name starts with, and an example has to stay
  pending. In your own Base name them `<date>-<slug>.md` and let them expire.
- There is no corpus here, so the dictionary's observation lines are marked `[unanchored]` (the owner's own
  statements, with no source text to check them against). Quote checking against a corpus is exercised by the
  machine's test fixture in `../example-tool/`.
