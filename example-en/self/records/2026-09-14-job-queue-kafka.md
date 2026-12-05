---
tool: adr
by: claude-code · claude-fable-5 · 2026-09-14
situation: The job queue (a Postgres table) backed up twice in one week; an engineer proposed moving background jobs to Kafka
verdict: Stay on Postgres; fix the two slow job classes and add a queue-wait alert before adding a datastore
chosen: agree
outcome: it was right — p95 queue wait fell from 9 s to 2.1 s after the two fixes, and there has been no backlog since (checked 2026-11-20)
---
## Basis
J1 · boring technology first: both backlogs came from two slow job classes, not from a limit of Postgres · J2 · Kafka is a one-way door for a team with one on-call rotation, and nobody had written what removing it would take · no similar record (this is the first one)

## Strongest counter
At ten times the volume a table-backed queue does hit a wall, and migrating under load is worse than migrating early.

## What would change this
Peak above 10,000 jobs/min, or p95 queue wait above 5 s for two weeks after the fixes.
