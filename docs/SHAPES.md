# SHAPES · shape v1 / v2 (the field table)

`shape_version: 1` or `shape_version: 2` (v2 is strictly backward-compatible with v1). Three strict shapes + one rule file + two index-only ones; optional fields may be added,
required fields may not. An unknown key in one of the three strict shapes is an ERROR. The truth of the field
table is `validate()` in `src/domain/shapes.rs`.

The frontmatter keys are English. The section headings and a handful of markers are on-disk vocabulary, not
prose: they are what the shape *is*. Each of them has two spellings, Chinese and English, and the machine reads
either one (D103). A Base written in English uses the right-hand column; nothing written in Chinese has to change,
and the two may be mixed in one repo. The English spellings are matched case-insensitively.

| where | Chinese | English |
|---|---|---|
| record sections | `依据` · `最强反证` · `什么会改判` | `Basis` (or `Evidence`) · `Strongest counter` (or `Counter`) · `What would change this` (or `What would flip it`) |
| proposal sections | `改成什么` · `为什么` · `最强反证` | `Change` · `Why` · `Strongest counter` |
| "nothing earlier", in a record's basis | `无类似记录` | `no similar record` |
| a heading inside the basis that marks rule ids as citations | `规则` | any heading containing `rule` (`### Rules`) |
| the owner agreed (`chosen`) | starts with `同意` · `同 ` · `按它` · `按 verdict` | starts with `agree` · `followed` · `as recommended` |
| who was right (`outcome`) | `它对` · `我对` / `你对` · `说不清` | `it was right` · `I was right` / `you were right` · `unclear` |
| RULES.md markers | `到期 2026-12-31` · `复核 2026-12` · a section whose title says `退役` | `expires 2026-12-31` (or `expires on`) · `review by 2026-12` (or `review`) · a section whose title says `retired` |
| dictionary observations | `## 观察` · `[未锚]` | `## Observations` · `[unanchored]` |

Inside the machine there is one vocabulary: a heading is mapped to its Chinese name when a file is parsed, and
every check reads that. Search results and the index show a heading as the file spells it. A section name is
matched whole, after any parenthetical gloss is dropped (`## Strongest counter (to B)` is `Strongest counter`).
Changing what a name *means* is still a new shape version and a `plug migrate`, not an edit.

## Entry (dictionary `dict/*.md` and playbooks `playbooks/*.md` share one shape)

| field | required | notes |
|---|---|---|
| kind | yes | concept / method / playbook |
| title | yes | Chinese goes here; the filename is always an ASCII slug |
| aliases | concept: yes (>=1; <2 is a WARNING) | Chinese spellings, English, abbreviations, ASR mistakes from the corpus |
| situation · when_not · stance | playbook: yes | the playbook's situation / counter-indication / stance (warning · diagnostic · active …) |
| legacy_id · origin | optional | old id; where it came from |

Body sections: dictionary `定义 · 观察 · 关系 · 注`; playbook `原理 · 问题 · 练习 · 信号 / 反模式 / 退出条件`
(and optionally `动作`). In English: `Definition · Observations · Relations · Note` and `Principle · Questions ·
Exercise · Signals / anti-patterns / exit`. Of these the machine reads only the observation section; the other
names are a convention, so keep to one set per Base. Links are `[[title or alias]]`, matched exactly as the title
or alias is written; across equipment, `[[equipment/title]]` — and that equipment has to be declared in
plug.yaml's `depends`.

Observation lines (the `- ` lines under `## 观察` or `## Observations`):

```
- statement [[link]]* ^pNNNN (src: doc-id#seq "anchor sentence")   sourced: the sentence must grep in that doc
- [?] statement … (src: …)                                          unreviewed (used during migration)
- a synthesis ^pNNNN (src: ^p0001 ^p0002)                           synthesis: cites other lines' anchors, which must exist
- a line with no original (src: doc-id p.12 [未锚])                 only from a proposal the owner approved;
                                                                    in English `(src: owner 2026-08 [unanchored])`
```

## Record (the flight log, `self/records/<date>-<slug>.md`)

| field | required | notes |
|---|---|---|
| kind | no (v2) | `decision` (default when `tool` is set) or `note` (auto-inferred when `tool` is absent or `none`; notes only need `situation`, `title`, or body and are excluded from sync-rate and 30-day outcome warnings) |
| tool · by · situation · verdict | yes for `decision` | by = pilot · model · date; written before the owner sees it (`PostToolUse` records a pre-reveal hash in `.kb/blind.jsonl`) |
| chosen · outcome | filled in later | chosen = what the owner picked; it counts as agreement when it equals the verdict, opens with an assent word (`同意` / `按它` / `agree` / `followed` / `as recommended`), or opens with the same option letter as the verdict. outcome may say `它对` / `我对` / `说不清`, or `it was right` / `I was right` / `unclear`; the last such marker in the text is the one counted |
| due | no | ISO day (`YYYY-MM-DD`) for a decision or note. Status, review and doctor use explicit due dates and apply implicit `outcome_days` reminders only to decisions. |
| supersedes | no (v2) | A unique earlier record or list of records to replace. `--history` includes older heads. `--view spine` controls presentation. |
| extends | no (v2) | A link to a separate judgment. Choices, outcomes and deadlines remain independent. |
| amends | no | Explicitly revises an earlier entry for review and reminders. See [the upgrade note](V3.md#read-decisions-and-their-sources). |
| topic · date | no (v2) | `topic` feeds topic activity and review. Use ISO dates. |

Three fixed body sections (for `decision` records): `依据` / `Basis` (any R-id it names must exist; citing `records/…` counts as citing a record, and `无类似记录` / `no similar record` says there is none; `(src: doc#seq "sentence")` or `^pNNNN` counts as a quote) · `最强反证` / `Strongest counter` · `什么会改判` / `What would change this`. A disagreement is `verdict != chosen`, computed when asked and never stored.

One thing to know when writing `verdict` and `chosen` in English: a value that opens with a single capital letter and a space or a colon is read as an option letter, so `A: sign for 12 months` against `A` is agreement, and so is `I would wait` against `I signed anyway`. Open a free-text verdict with a word, not with `A …` or `I …`.

The Stop hook (`plug gate stop`) nudges once at the end of a session if none was written; it never blocks, and `.plug-off` silences it.

## Proposal (a refit request, `proposals/pending/<date>-<slug>.md`)

| field | required | notes |
|---|---|---|
| target | yes | the target file's path (a new file still gets a path) |
| base | yes | the target's current git blob short hash (`plug hash <file>`); `new` for a new file |
| from | yes | the record that triggered it, or `学:doc-id` |

Three body sections: `改成什么` / `Change` (a ```diff Unified Diff code block for existing files, a whole-file ```` ```md ```` code block for `base: new` or full replacement, or `retire` on the first line) · `为什么` / `Why` · `最强反证` / `Strongest counter`. Approved ones go to `applied/`, rejected or expired ones to `rejected/` with a final `rejected: date · reason` line. A pending one expires 30 days after the date its file name starts with (or, with no date in the name, after its first commit).

Every proposal ends with the owner's copy-paste block — `plug check` warns (code `footer`) when a pending one
does not have it. Two forms, because `!` runs inside the pilot's own environment and `plug apply` refuses that:
the chat form has to carry `--owner`. The block is generated by `apply.owner_lines()`, which is the only place
its wording lives.

```
in a terminal:  plug apply proposals/pending/<file>.md
                plug apply proposals/pending/<file>.md --reject "reason"
from the chat:  ! plug apply proposals/pending/<file>.md --owner
                ! plug apply proposals/pending/<file>.md --reject "reason" --owner
look first (anyone, anywhere):  plug apply proposals/pending/<file>.md --dry-run
```

## The rule file self/RULES.md (not a shape — one file)

Header `model: … reviewed: YYYY-MM-DD`; `## section` = a tier; every line `- R12 · statement [YYYY-MM · source]`.
`到期 YYYY-MM-DD` / `expires YYYY-MM-DD` in a section title (expired = the whole section is void → WARNING) and
`复核 YYYY-MM` / `review by YYYY-MM` (past → WARNING) are read by the machine. The file ends with `## 已退役` /
`## Retired`: a rule cited from there draws a `rid_retired` WARNING, and its lines need no date.

## Material (`tools/<t>/materials/*.md`)

`date` (required, YYYY-MM-DD) · `kind` (shelf life is looked up by kind in plug.yaml's `ttl_days`) · `title` ·
`source` optional. Expired is a WARNING, and the date must be stated when the material is used.

## Manual (`tools/<t>/SKILL.md`) and the equipment template

`name` · `description` required; `when_to_use` · `disable-model-invocation` · `user-invocable` optional.
`disable-model-invocation: true` marks sensitive equipment: the model never reaches for it on its own, and the
flag is passed through to Codex's `agents/openai.yaml` as `allow_implicit_invocation: false`.

Every manual opens with three lines:

```
Where: anywhere (default: back home, in the content repo)
Needs Base: yes / no
Product copies: none by default — products go to `work/<equipment>/`
```

Five invariants hold for all equipment: products go to `work/`; a record holds a judgment only; development
happens in `workshop/`; registering an equipment in plug.yaml is what makes it protected; the user-level skill
copy is a manual trigger (`plug init --link-skills`).

Building new equipment: build it in `workshop/<name>/` → write the three header lines → move it to
`tools/<name>/` and register it in plug.yaml.

A manual may feed evidence, draw boundaries and fix the output format. It may not carry a situation routing
table or a pre-decided conclusion, and it says outright that the Base and the corpus are *one* source of
evidence, not the only one: the agent's own knowledge stays in play, and where the two conflict both are shown
with their sources. "Leave the Base out of this one" returns the bare model at any moment. Whether a manual
helps at all is testable — run the same situations with and without the equipment; if with is worse, the manual
is wrong.

## The free zones

`work/<equipment>/` (products) and `workshop/<equipment>/` (building new equipment) are never walked, never
indexed, and never protected — and neither is anything under `tools/` that no registered equipment claims.
Deny rules and pre-commit only ever cover `self/` and the equipment registered in plug.yaml.

## Index-only (nothing is written)

- **doc**: derived from a corpus file — `id` (frontmatter id → header `BVID:` / `ID:` → filename) · `title` ·
  `date` · `kind` · `speaker` · `series` (the prefix before the first separator in the title, verbatim).
  Three file forms: frontmatter text; a lecture (`Title / BVID / Date` header + `==== 纯文本 ====`, only that
  section is indexed); a cleaned transcript (6-line header + `====` + `[m:ss]` / `[¶n]` paragraphs).
- **chunk**: its doc · sequence number (paragraph number; window number for a single-paragraph doc) · line range
  · position (timestamp).

## plug.yaml

`machine` (pins the machine version) · `shape_version` (1 or 2) · `self` · `proposals` · `index` (default `.kb/state.sqlite`) · `books_index` (default `.kb/books.sqlite`) · `index_md` · `numbers` · `hooks` · `pin` · `memory` (default `self/memory`) · `logs` (optional legacy daily export directory and Stop-hook sync opt-in) · `language` · `tools[{name, path, depends, ttl_days, unreviewed, outcome_days}]` · `pilots{name: {skills, user_skills}}` · `outbound[{tool, match, except}]` · `protected` / `unprotected` · `protect` · `exclude` · `corpus[{path, tool, sub}]` · `books` · `aliases` (YAML/TSV/Markdown alias files or inline map) · `prompt_hints[{id, pattern, hint, cooldown_hours}]` · `outcome_days` · `review_interval_days` · `topic_pulse_sessions` · `topic_pulse_fragments`. The only place in a content repo where a path may appear.

Two defaults are Chinese: when plug.yaml does not set them, `numbers` is `self/数字.md` and `language` is `中文`. An English Base sets both, as `example-en/plug.yaml` does (`numbers: self/numbers.md`, `language: English`).

`exclude:` is a list of globs that `walk()` skips, so those files never reach the index, the check-up or the
human-readable index. It is a **visibility** switch and nothing else: an excluded file is exactly as protected as
it was, and pre-commit still refuses it. Use it for content the owner does not want retrievable — a private
fact sheet, a working directory sitting inside an area the machine would otherwise walk.

`protect:` is a list of extra globs the berserk lock covers, on top of `protected`. **Both layers read it**:
`plug init` turns each entry into a deny rule and `config.is_protected` hands it to pre-commit, so a path the
owner declares protected is protected in both layers or in neither — protection is never one-layered. It cannot
override the two hard exemptions: the free zones `work/` and `workshop/`, and anything under `tools/` that no
registered equipment claims. Use it for a directory an equipment carries that shape v1 does not name — a kit of
source documents, say.

`corpus:` mounts corpus directories that do not sit under `tools/<equipment>/corpus/`, so a content repo may keep
one shared corpus at its root:

```yaml
corpus:
  - {path: corpus/clean, tool: analysis, sub: clean}   # sub: clean | raw, exactly as under an equipment
```

`tool` only labels the rows (which equipment the material belongs to); `sub: clean` wins over `sub: raw` for the
same doc id, the same rule as inside an equipment. A declared directory that does not exist is a WARNING
(`corpus_path`), not a silent skip. Everything a corpus costs is paid per file at index time, so mount the
material you actually search, not everything you own.
