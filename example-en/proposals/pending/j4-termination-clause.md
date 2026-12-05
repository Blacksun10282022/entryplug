---
target: self/RULES.md
base: 44e2a318
from: records/2026-10-20-observability-three-year-term.md
---
## Change
J4 gains the clause the observability contract was missing.

```diff
@@ -11,3 +11,3 @@
 - J3 · Buy what is not the product; build only what customers pay us for [2026-08 · example]
-- J4 · No vendor term longer than 12 months in the first year with that vendor (review by 2027-12) [2026-08 · example]
+- J4 · No vendor term longer than 12 months in the first year with that vendor, and no term of any length without a termination clause (review by 2027-12) [2026-08 · example]
 - J5 · A benchmark we did not run on our own workload is a claim, not evidence [2026-09 · example]
```

## Why
The 24-month observability term was signed against J4, and what hurt afterwards was not its length alone: there was no way out when the per-host price changed in month two. The rule as written would not have caught a 12-month term with the same hole.

## Strongest counter
Small vendors often refuse termination for convenience outright. A rule this strict could leave the owner with no contract to sign at all, where a written price lock would have been enough.

---
The owner decides. Copy one line. The chat form carries `--owner` because `!` runs inside the
pilot's own environment, which `plug apply` refuses on sight:

```
in a terminal:  plug apply proposals/pending/j4-termination-clause.md
                plug apply proposals/pending/j4-termination-clause.md --reject "reason"
from the chat:  ! plug apply proposals/pending/j4-termination-clause.md --owner
                ! plug apply proposals/pending/j4-termination-clause.md --reject "reason" --owner
look first (anyone, anywhere):  plug apply proposals/pending/j4-termination-clause.md --dry-run
```
