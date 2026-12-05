---
kind: method
title: exit-cost estimate
aliases: [exit cost, exit plan, cost of leaving]
---
## Definition
One page, written before the decision: what leaving this vendor or this technology would take. Three lines only: the engineer-weeks to migrate, the dollars to get the data out, and the spend still committed on the day you leave. It is not a forecast; it turns "we could always switch" into a number someone can check.

## Observations
- An estimate written after signing is a regret, not an input: the number has to exist before the decision does ^p0011 (src: owner 2026-08 [unanchored])
- "Unknown" is a legal entry; three unknowns mean the decision is not ready, whatever the deadline says ^p0012 (src: owner 2026-10 [unanchored])

## Trigger
- Before signing, adopting or migrating anything J2 covers: more than two weeks to undo.

## Steps
1. Migration: which systems read or write it, and how many engineer-weeks to move each.
2. Data: its size, the egress price, and whether an export exists in a format someone else can load.
3. Commitment: the months left on the term times the monthly price, on the day you would leave.
4. Put the sum next to the saving on offer. The sum is what the discount costs.

## Anti-patterns
- Filling an unknown with "probably fine"; estimating the migration and forgetting the committed spend.

## Relations
- Puts a number on [[reversibility]] · called for by [[A vendor offers a discount for a multi-year term]] and [[Someone proposes a new datastore or queue]]
