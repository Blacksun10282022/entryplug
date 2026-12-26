---
kind: decision
tool: release
by: claude-code · example-model · {today}
situation: Fictional deployment issue — canary rollout of worker release v2.4 spiked p95 job latency after a schema migration; proposal was to scale out workers and push forward
verdict: Halt the canary, roll back the worker image, and inspect query plans in staging before scaling infrastructure
chosen: agree — halted the canary and rolled back the worker image
outcome: it was right — p95 latency recovered in five minutes and staging query plans revealed a missing composite index, avoiding extra cluster spend (fictional example)
topic: deployment
---
## Basis
J1 · pausing and reverting the canary stops user-facing latency immediately · J2 · no query plan or workload measurement shows that adding worker nodes fixes the bottleneck · J3 · keeping the additive migration intact while reverting application code preserves a clean rollback path · no similar record (starter example)

## Strongest counter
Temporarily scaling worker replicas might absorb the backlog faster if the migration itself is already complete and cannot wait for a redeploy.

## What would change this
Metrics proving the queue backlog is purely CPU-bound under normal query latency and rolling back code breaks compatibility with already-written rows.
