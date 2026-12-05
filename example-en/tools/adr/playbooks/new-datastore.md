---
kind: playbook
title: Someone proposes a new datastore or queue
situation: A teammate wants to add a database, a queue or a framework to fix a pain the current stack has this month
when_not: The current stack has a written, measured failure that tuning has not removed
stance: diagnostic
---
## Principle
Every new component is one more thing to run, monitor and be paged for. For a small on-call rotation that cost is permanent, while the pain is usually local (J1). Adding one is seldom a two-way door: see [[reversibility]]. Find out first whether the pain belongs to the tool or to how it is used.

## Questions
- Is the failure written down with numbers from our own workload? Default: no, and a benchmark from somewhere else does not count (J5).
- What is the cheapest fix inside the current stack, and has it been tried? Default: not tried.
- If we add it and regret it, what does removing it take? Default: unknown, so write the [[exit-cost estimate]].

## Exercise
- Name the one number that, measured for two weeks, would prove the current stack cannot do the job.

## Signals / anti-patterns / exit
- Signals: the proposal names a product before it names a failure; the evidence is a blog post.
- Anti-patterns: adopting it "just for this one service"; deciding during the incident.
- Exit: the measured number crosses the line that was written down beforehand; from then on this playbook no longer applies.
