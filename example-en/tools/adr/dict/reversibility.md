---
kind: concept
title: reversibility
aliases: [one-way door, two-way door, lock-in, switching cost]
---
## Definition
What it costs, in weeks and in dollars, to undo a decision once it is made. If undoing it takes less than two weeks of one engineer, it is a two-way door: decide fast and correct later. Anything dearer is a one-way door and is decided slowly, with the cost of leaving written down first (J2).

## Observations
- The cost of leaving grows with every integration built on top, so it is cheapest to estimate on day one and dearest to discover at renewal ^p0001 (src: owner 2026-08 [unanchored])
- A contract term is part of reversibility: twelve months signed are twelve months that cannot be undone at any price ^p0002 (src: owner 2026-10 [unanchored])
- Synthesis: a discount is worth comparing only against migration work plus egress plus the spend still committed ^p0003 (src: ^p0001 ^p0002)

## Relations
- Measured with an [[exit-cost estimate]] · what a term discount is paid for ([[A vendor offers a discount for a multi-year term]]) · what a new component quietly spends ([[Someone proposes a new datastore or queue]])

## Note
Example entry. The everyday shape of a one-way door: the migration nobody budgeted for, noticed the week a contract renews.
