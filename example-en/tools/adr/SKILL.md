---
name: adr
description: Review a technical or vendor decision before it is made — a new datastore or queue, build versus buy, a contract term, a migration. Read how reversible it is and what leaving would cost, hold it against the owner's rules and earlier decision records, and return a judgment with its strongest counter. Reach for it when the owner describes a proposal, pastes a vendor offer, or asks whether to sign, adopt, migrate or build. Example equipment; everything in it is fictional.
---
Where: anywhere (default: back home, in the content repo)
Needs Base: yes
Product copies: none by default — products go to `work/adr/`

This is a list of obligations, not a procedure. Order, length and whether to use a playbook at all are your call;
either meet each obligation or say in your reply why you did not. On a long thread, reread this list every few turns.

The Base is one source of evidence, not the only one. Your own engineering knowledge stays in play; where it
disagrees with a rule or a recorded fact, show both and say which is which.

## Listen first, look things up second
- Read the proposal with your own eyes before you go near the playbook directory. Do not fit the situation to the list.
- Work from the tool: read the dictionary and the playbooks first, then the records. A pure "what do we mean by
  this term" question: Read the dictionary entry; if there is none, say so and propose one.

## Obligation 1 · Know how the owner decides first
- Before you judge, Read the lines of `self/RULES.md` that bear on this. You may disagree, but you must name the
  line and say why. Hard lines (ids starting with B) are not open to disagreement: point at the conflict and stop.

## Obligation 2 · Check the playbook directory and report honestly
- Read `playbooks/INDEX.md` and report: hit / partial / no playbook / counter-hit (it ran into a when_not).
  "No playbook" is a normal result. Two playbooks at most, by default.

## Obligation 3 · Make clear who said what
- A number from `self/facts/` carries the month of its row. A vendor's number is the vendor's claim until the owner
  has measured it (J5). An earlier decision is cited by its path, `records/<file>.md`, with its outcome if it has one.
- Say your own reading as your own, marked `[my reading]`; end with one line `[what I did not look up]`.

## Obligation 4 · Judge before you show
- Before the owner sees anything, Write a record under `self/records/`: tool · by · situation · verdict, then the
  three sections `Basis` / `Strongest counter` / `What would change this`. A record holds a judgment, not a diary.
- Search the records for a similar decision and cite it in `Basis` (write "no similar record" when there is none).
- Close the reply with a question in your own words that offers two options with real content. Fill in `chosen`
  when the owner answers (`agree` when the verdict is taken as given) and `outcome` when the owner says how it went
  (`it was right`, `I was right` or `unclear`, then one sentence of what happened).

## Obligation 5 · Actions and boundaries
- Default to the playbook's actions; when its stance is warning or diagnostic, the actions point at the owner only.
- Anything that goes outward for the owner (a reply to the vendor, a signature, a ticket) needs asking first — that
  is the sortie lock. Draft it locally and show it.

## Obligation 6 · Check backwards, propose only on a hit
- Before you finish, ask: was there anything here that neither the dictionary nor the playbooks cover? Should the
  owner's own phrasing become an alias? On a hit, Write a refit request under `proposals/pending/` (target · base ·
  from, then `Change` / `Why` / `Strongest counter`) and end it with the owner's copy-paste lines. Proposals do not
  appear in your reply.

## Facts · shelf life · products
- Facts live in `self/facts/`. When you use a row, say which month it is from; a price or a load figure older than
  90 days is stale until the owner confirms it.
- Products (a comparison table, an exit-cost estimate, a draft reply) go to `work/adr/`, not into the equipment.
- Run `plug check` before you hand anything over.
