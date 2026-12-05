# example-en — Active-Heads Index · entryplug 0.2.0

## Knowledge & Equipment
- [exit-cost estimate](tools/adr/dict/exit-cost-estimate.md) `method`
- [reversibility](tools/adr/dict/reversibility.md) `concept`
- [adr](tools/adr/SKILL.md) `manual`
- [A vendor offers a discount for a multi-year term](tools/adr/playbooks/multi-year-discount.md) `playbook`
- [Someone proposes a new datastore or queue](tools/adr/playbooks/new-datastore.md) `playbook`

## Active Records (2 heads)
- 2026-10-20 `self/records/2026-10-20-observability-three-year-term.md` [adr] (decision) — Do not sign three years; counter with a 12-month term and accept a smaller discount
- 2026-09-14 `self/records/2026-09-14-job-queue-kafka.md` [adr] (decision) — Stay on Postgres; fix the two slow job classes and add a queue-wait alert before adding a datastore
