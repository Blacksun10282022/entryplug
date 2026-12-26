use crate::util;
use chrono::{Datelike, NaiveDate};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

const USAGE: &str = "usage: plug new <path> [--profile basic|developer|personal]";
const GITATTRIBUTES: &str = "* text=auto eol=lf\n";
const OWNER_APPROVAL_BLOCK: &str = "\
in a terminal:  plug apply proposals/pending/<file>.md
                plug apply proposals/pending/<file>.md --reject \"reason\"
from the chat:  ! plug apply proposals/pending/<file>.md --owner
                ! plug apply proposals/pending/<file>.md --reject \"reason\" --owner
look first (anyone, anywhere):  plug apply proposals/pending/<file>.md --dry-run";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Profile {
    Basic,
    Developer,
    Personal,
}

impl Profile {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "basic" => Some(Self::Basic),
            "developer" => Some(Self::Developer),
            "personal" => Some(Self::Personal),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Basic => "basic",
            Self::Developer => "developer",
            Self::Personal => "personal",
        }
    }

    fn facts_file(self) -> &'static str {
        match self {
            Self::Developer => "self/facts/stack.md",
            Self::Basic | Self::Personal => "self/facts/context.md",
        }
    }

    fn record_slug(self) -> &'static str {
        match self {
            Self::Basic => "example-deploy-rollout",
            Self::Developer => "example-canary-deploy",
            Self::Personal => "example-selfhost-deploy",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct NewArgs {
    target_raw: String,
    profile: Profile,
}

#[derive(Debug, PartialEq, Eq)]
enum ParseOutcome {
    Help,
    Run(NewArgs),
}

fn parse_profile_val(current: Option<Profile>, val: &str) -> Result<Profile, String> {
    if current.is_some() {
        return Err("new: --profile specified more than once".into());
    }
    Profile::parse(val).ok_or_else(|| {
        format!("new: unknown --profile '{}' (expected basic, developer, or personal)", val)
    })
}

fn parse_args(args: &[String]) -> Result<ParseOutcome, String> {
    if args.is_empty() {
        return Err(USAGE.into());
    }
    let (mut target_raw, mut profile, mut positional_only, mut i) = (None, None, false, 0);
    while i < args.len() {
        let a = args[i].as_str();
        if !positional_only {
            match a {
                "-h" | "--help" => return Ok(ParseOutcome::Help),
                "--" => { positional_only = true; i += 1; continue; }
                "--profile" => {
                    let val = args.get(i + 1)
                        .ok_or_else(|| "new: --profile requires a value (basic, developer, or personal)".to_string())?;
                    profile = Some(parse_profile_val(profile, val)?);
                    i += 2;
                    continue;
                }
                s if s.starts_with("--profile=") => {
                    profile = Some(parse_profile_val(profile, &s["--profile=".len()..])?);
                    i += 1;
                    continue;
                }
                s if s.starts_with('-') => return Err(format!("new: unknown option '{}'", s)),
                _ => {}
            }
        }
        if target_raw.is_some() {
            return Err(format!("new: unexpected argument '{}'", a));
        }
        target_raw = Some(a.to_string());
        i += 1;
    }
    let Some(path) = target_raw else { return Err(USAGE.into()); };
    if path.trim().is_empty() {
        return Err("new: target path cannot be empty".into());
    }
    Ok(ParseOutcome::Run(NewArgs { target_raw: path, profile: profile.unwrap_or(Profile::Basic) }))
}

fn clean_target(raw: &str) -> PathBuf {
    Path::new(raw).components().collect()
}

fn validate_target(target: &Path) -> Result<(), String> {
    if target.as_os_str().is_empty() {
        return Err("target path cannot be empty".into());
    }
    let shown = util::posix_str(target);
    for part in target.ancestors().filter(|p| !p.as_os_str().is_empty()){
        if let Ok(m)=fs::symlink_metadata(part) {
            #[cfg(windows)]
            let link={use std::os::windows::fs::MetadataExt; m.file_attributes()&0x400!=0};
            #[cfg(not(windows))]
            let link=m.is_symlink();
            if link{return Err("refusing symlink path".into());}
        }
    }
    if matches!(target.components().next_back(), Some(Component::ParentDir)) {
        return Err(format!("refusing parent directory path '{}'", shown));
    }
    match fs::symlink_metadata(target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!("refusing symlink path '{}'", shown));
            }
            if !meta.is_dir() {
                return Err(format!("path exists and is not a directory '{}'", shown));
            }
            let mut entries = fs::read_dir(target)
                .map_err(|e| format!("cannot inspect '{}': {}", shown, e))?;
            if entries.next().is_some() {
                return Err(format!("directory is not empty '{}'", shown));
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot access '{}': {}", shown, e)),
    }
}

fn render_plug_yaml(profile: Profile) -> String {
    let (mcp_rule, extra_outbound, extra_exclude, outcome_days, review_days, prompt_hints) = match profile {
        Profile::Basic => (
            r#""(?i)^mcp__.*(send|post|submit|pay|email|message|publish)""#,
            "",
            "",
            30,
            7,
            "",
        ),
        Profile::Developer => (
            r#""(?i)^mcp__.*(send|post|submit|pay|email|message|publish)""#,
            r#"  - tool: "^(Bash|PowerShell|shell|run_command|send_command_input)$"
    match: "(?i)\\b(cargo\\s+publish|npm\\s+publish|pnpm\\s+publish|twine\\s+upload|docker\\s+push|kubectl\\s+(?:apply|delete|rollout)|terraform\\s+(?:apply|destroy)|helm\\s+(?:install|upgrade|uninstall))\\b"
"#,
            "  - self/facts/local-env.md\n  - self/facts/credentials-notes.md\n",
            14,
            7,
            r#"
prompt_hints:
  - id: deploy-guard
    pattern: "(?i)\\b(deploy|migration|rollback|cutover|outage)\\b"
    hint: "Check self/RULES.md (J1-J4) and prior self/records/ before recommending a rollout or migration."
    cooldown_hours: 3.0
"#,
        ),
        Profile::Personal => (
            r#""(?i)^mcp__.*(send|post|submit|pay|email|message|publish|reply|forward|transfer|book|invite|delete)""#,
            "",
            "  - self/facts/contacts.md\n  - self/facts/finance.md\n  - self/facts/health.md\n  - \"self/memory/private/**\"\n",
            30,
            14,
            r#"
prompt_hints:
  - id: commitment-guard
    pattern: "(?i)\\b(contract|lease|subscription|purchase|renewal)\\b"
    hint: "Check self/RULES.md and prior self/records/ before recommending a commitment; never surface excluded private facts."
    cooldown_hours: 3.0
"#,
        ),
    };
    format!(
        r#"# plug.yaml — standalone Entry Plug Base ({profile} profile). All paths are relative to this file.
machine: entryplug {version}
shape_version: 2

self: self
proposals: proposals
index: .kb/state.sqlite
index_md: index.md
numbers: self/numbers.md
hooks: .kb/hooks
pin: .kb/pin.md
memory: self/memory
language: English
outcome_days: {outcome_days}
review_interval_days: {review_days}

tools: []

pilots:
  claude-code: {{skills: .claude/skills, user_skills: "~/.claude/skills"}}
  codex: {{skills: .agents/skills, user_skills: "~/.agents/skills"}}
  antigravity: {{skills: .agents/skills, user_skills: "~/.gemini/config/skills"}}

outbound:
  - tool: "^(Bash|PowerShell|shell|run_command|send_command_input)$"
    match: "(?i)\\b(curl|wget|ssh|scp|sendmail|Invoke-WebRequest|Invoke-RestMethod)\\b"
  - tool: "^(Bash|PowerShell|shell|run_command|send_command_input)$"
    match: "(?i)\\bgit\\b(?:\\s+-\\S+(?:\\s+[^-\\s]\\S*)?)*\\s+push\\b"
  - tool: "^(Bash|PowerShell|shell|run_command|send_command_input)$"
    match: "(?im)(?:^|[;&|(]\\s*)gh\\s"
{extra_outbound}  - tool: "^Artifact$"
  - tool: {mcp_rule}

protected:
  - self/RULES.md
  - "self/facts/**"
  - self/style.md
  - "tools/**"
  - plug.yaml
unprotected:
  - "**/corpus/**"
  - "work/**"
  - "workshop/**"

# Visibility switch only: excluded files stay out of .kb/state.sqlite and MCP search,
# while remaining protected from pilot edits under self/facts/**.
exclude:
  - "self/facts/private/**"
  - self/facts/private.md
{extra_exclude}{prompt_hints}"#,
        profile = profile.name(),
        version = util::VERSION,
    )
}

fn render_gitignore(profile: Profile) -> String {
    let mut lines = vec![
        "# Rebuilt index, hook stamps, and mirrored pilot skills",
        ".kb/",
        ".claude/skills/",
        ".agents/skills/",
        "",
        "# Temporary soft-gate bypass (never commit)",
        ".plug-off",
        "",
        "# Local private facts (excluded in plug.yaml and ignored by git by default)",
        "self/facts/private.md",
        "self/facts/private/*",
        "!self/facts/private/README.md",
    ];
    match profile {
        Profile::Basic => {}
        Profile::Developer => lines.extend([
            "self/facts/local-env.md",
            "self/facts/credentials-notes.md",
            "",
            "# Local secrets and environment files",
            ".env",
            ".env.*",
            "*.pem",
            "*.key",
        ]),
        Profile::Personal => lines.extend([
            "self/facts/contacts.md",
            "self/facts/finance.md",
            "self/facts/health.md",
            "self/memory/private/*",
            "!self/memory/private/README.md",
            "",
            "# Optional local transcripts and secrets",
            "logs/",
            ".env",
            ".env.*",
            "*.pem",
            "*.key",
        ]),
    }
    lines.join("\n") + "\n"
}

fn render_private_marker(profile: Profile) -> String {
    let posture = match profile {
        Profile::Basic => "Keep this Base separate from the public entryplug machine repo; use local git or a private remote.",
        Profile::Developer => "Keep this engineering Base separate from public repos; never commit tokens, client data, or production secrets.",
        Profile::Personal => "High-privacy personal Base: keep local-only or back up only to a private encrypted remote; keep private facts and private memory untracked.",
    };
    format!(
        "# Private Entry Plug workspace ({profile} profile)\n\n\
         {posture}\n\
         - Excluded facts listed in `plug.yaml` (`exclude:`) are never indexed or searchable via MCP.\n\
         - `.plug-off` is not created by default; create it only to pause soft gates temporarily (the berserk lock stays armed).\n",
        profile = profile.name(),
    )
}

fn render_rules(profile: Profile, today: &str, ym: &str, next_year: i32) -> String {
    let (title, hard, judgment, plan, values, retired) = match profile {
        Profile::Basic => (
            "starter Base — replace with your own",
            format!(
                "- B1 · Never send messages, push code, or act externally without explicit owner approval [{ym} · starter]\n\
                 - B2 · Keep secrets, credentials, and excluded private facts out of replies and tracked records [{ym} · starter]"
            ),
            format!(
                "- J1 · Prefer reversible changes first; write down the rollback path before making a hard-to-undo move [{ym} · starter]\n\
                 - J2 · Separate measured facts from assumptions; verify the failure before adding new complexity [{ym} · starter]\n\
                 - J3 · Keep scope small and review recurring patterns before turning them into equipment (review by {next_year}-12) [{ym} · starter]"
            ),
            format!("- P1 · Build a clean judgment log first and add equipment only when a question repeats [{ym} · starter]"),
            "1 reversible > fast · 2 measured > assumed · 3 clear > clever",
            format!("- J0 · Keep every note in one unstructured document [{ym} · starter] (retired {ym}: replaced by structured records)"),
        ),
        Profile::Developer => (
            "developer starter Base — replace with your own",
            format!(
                "- B1 · Never push code, publish packages, or run mutating production deploy commands without owner approval [{ym} · starter]\n\
                 - B2 · Never copy secrets, tokens, or excluded local environment notes into records, diffs, or replies [{ym} · starter]"
            ),
            format!(
                "- J1 · Rollback before heroics: pause and revert a degraded rollout before debugging live traffic [{ym} · starter]\n\
                 - J2 · Measured failure first: reproduce with our own metrics or staging data before adding dependencies or infrastructure [{ym} · starter]\n\
                 - J3 · Reversible migrations only: separate schema expansion from destructive cleanup so releases can roll back cleanly [{ym} · starter]\n\
                 - J4 · Write down operational cost and exit cost before adopting a new service or datastore (review by {next_year}-12) [{ym} · starter]"
            ),
            format!("- P1 · Favor reliability, testability, and fast rollbacks over new platform categories [{ym} · starter]"),
            "1 reversible > fast · 2 measured > assumed · 3 boring stack > extra moving parts · 4 written > verbal",
            format!("- J0 · Ship hotfixes directly to production without staging verification [{ym} · starter] (retired {ym}: conflicts with J1 and J2)"),
        ),
        Profile::Personal => (
            "personal starter Base — replace with your own",
            format!(
                "- B1 · Never send emails, messages, bookings, payments, or external posts without explicit owner confirmation [{ym} · starter]\n\
                 - B2 · Never surface excluded private facts, financial details, or personal contacts in indexed records or external drafts [{ym} · starter]"
            ),
            format!(
                "- J1 · Default to reversible steps: avoid fragile changes right before deadlines, travel, or offline windows [{ym} · starter]\n\
                 - J2 · Verify the failure with concrete evidence before replacing a working tool or workflow [{ym} · starter]\n\
                 - J3 · Sleep on major commitments: wait 24 hours and write the downside before locking into a recurring cost (review by {next_year}-12) [{ym} · starter]\n\
                 - J4 · Keep personal systems low-maintenance; choose fewer moving parts you can restore in one evening [{ym} · starter]"
            ),
            format!("- P1 · Keep personal notes minimal, local-first, and easy to audit without extra sync services [{ym} · starter]"),
            "1 privacy > convenience · 2 reversible > urgent · 3 low maintenance > extra features · 4 written > ad hoc",
            format!("- J0 · Store personal notes and credentials in the same synced folder [{ym} · starter] (retired {ym}: conflicts with B2)"),
        ),
    };
    format!(
        "# Rules ({title})\n\
         model: <your-pilot-model>      reviewed: {today}\n\n\
         ## Hard lines (stop on contact; the pilot names the conflict and may not overrule it)\n\
         {hard}\n\n\
         ## Judgment rules (the pilot may disagree, naming the rule and why; the owner decides)\n\
         {judgment}\n\n\
         ## Current plan (expires {next_year}-12-31; once it lapses, ask for a rewrite)\n\
         {plan}\n\n\
         ## Value ordering (hard lines are boundaries, not part of the ordering)\n\
         {values}\n\n\
         ## Retired\n\
         {retired}\n"
    )
}

fn render_style(profile: Profile) -> String {
    match profile {
        Profile::Basic => "\
# Reply style (starter — replace with your own)

- English, short sentences, judgment first and reasons after.
- Separate verified facts from assumptions; label dates and sources.
- Skip filler and close with two concrete options (the owner may pick neither).
",
        Profile::Developer => "\
# Reply style (developer starter — replace with your own)

- English, concise engineering prose: judgment first, then blast radius, evidence, and rollback path.
- Every metric carries its unit, window, and month; unmeasured claims stay labelled as assumptions.
- Close with two concrete technical options that differ in reversibility and effort.
",
        Profile::Personal => "\
# Reply style (personal starter — replace with your own)

- English, calm and direct: lead with the recommendation, then tradeoffs and hidden maintenance cost.
- Never repeat sensitive private facts verbatim in replies or drafts.
- Close with one low-friction next step and two realistic options (doing nothing is a valid option).
",
    }
    .into()
}

fn render_facts(profile: Profile, ym: &str) -> String {
    match profile {
        Profile::Basic => format!(
            "# Facts (starter placeholders — replace with checkable facts)\n\n\
             | as of | topic | fact | source |\n\
             |---|---|---|---|\n\
             | {ym} | scope | Single-owner local Base; no external sync enabled | owner (starter) |\n\
             | {ym} | workflow | Decisions are logged under self/records/ and reviewed weekly | owner (starter) |\n"
        ),
        Profile::Developer => format!(
            "# Stack facts (synthetic placeholders — replace with your real system facts)\n\n\
             | as of | component | fact | source |\n\
             |---|---|---|---|\n\
             | {ym} | service | Single web service + background worker; canary deploys before full rollout | starter placeholder |\n\
             | {ym} | datastore | Managed relational database; migrations stay backward-compatible across one release | starter placeholder |\n\
             | {ym} | release | Staging mirrors production schema; rollback target is under 10 minutes | starter placeholder |\n"
        ),
        Profile::Personal => format!(
            "# Personal context (non-sensitive placeholders — keep sensitive items in excluded private files)\n\n\
             | as of | area | fact | source |\n\
             |---|---|---|---|\n\
             | {ym} | cadence | Weekly review of open decisions; major changes wait when travel is within 48 hours | owner (starter) |\n\
             | {ym} | hosting | Small self-hosted container stack with pinned tags and local nightly backups | starter placeholder |\n"
        ),
    }
}

fn render_private_facts_readme(profile: Profile) -> String {
    let extra = match profile {
        Profile::Basic => "Files placed here (and `self/facts/private.md`) are matched by `exclude:` in `plug.yaml`.",
        Profile::Developer => "Files placed here (plus `self/facts/local-env.md` and `self/facts/credentials-notes.md`) are matched by `exclude:` in `plug.yaml`.",
        Profile::Personal => "Files placed here (plus `self/facts/private.md`, `contacts.md`, `finance.md`, `health.md`, and `self/memory/private/**`) are matched by `exclude:` in `plug.yaml`.",
    };
    format!(
        "# Excluded private facts ({profile} profile)\n\n\
         {extra}\n\
         - Never indexed into `.kb/state.sqlite` or `index.md`, and never returned by `plug search` or MCP.\n\
         - Still protected from pilot edits by `self/facts/**` under `protected:` in `plug.yaml`.\n\
         - Gitignored by default so local notes stay off remotes unless you intentionally remove the ignore rule.\n",
        profile = profile.name(),
    )
}

fn render_local_env_fact(ym: &str) -> String {
    format!(
        "# Local environment notes (excluded from index and gitignored)\n\n\
         Use this file for non-secret local notes (for example staging hostnames or port conventions).\n\
         Never store raw passwords, API keys, or private keys here.\n\n\
         | as of | item | note |\n\
         |---|---|---|\n\
         | {ym} | local-staging | Synthetic placeholder — replace locally |\n"
    )
}

fn render_personal_private_fact(ym: &str) -> String {
    format!(
        "# Private personal facts (excluded from index and gitignored)\n\n\
         Keep sensitive personal context local here (never indexed, never pushed, still protected from pilot edits).\n\
         Never paste raw passwords, card numbers, or private keys.\n\n\
         | as of | topic | note |\n\
         |---|---|---|\n\
         | {ym} | placeholder | Synthetic local-only row — replace locally |\n"
    )
}

fn render_private_memory_readme() -> String {
    "\
# Excluded private memory (personal profile)

Files placed in this directory are matched by `exclude: [\"self/memory/private/**\"]` in `plug.yaml`
and gitignored by default. Keep unindexed private reminders here instead of `self/memory/`.
"
    .into()
}

fn render_example_record(profile: Profile, today: &str) -> String {
    let (tool, situation, verdict, chosen, outcome, basis, counter, flip) = match profile {
        Profile::Basic => (
            "ops",
            "Fictional deployment issue — web app rollout raised checkout 5xx errors after a config change; teammate proposed patching live instead of rolling back",
            "Roll back to the previous release immediately and reproduce the config error in staging before redeploying",
            "agree — rolled back to the previous release first",
            "it was right — error rate returned to baseline in four minutes and staging caught a missing feature flag default before the next deploy (fictional example)",
            "J1 · rolling back to the known-good release is immediately reversible, whereas live patching widens the blast radius · J2 · the failing config path has not yet been isolated with staging evidence · no similar record (starter example)",
            "A live hotfix could fix the missing default in one step without triggering a full redeploy cycle.",
            "A single reversible toggle that disables the broken code path immediately without deploying new artifacts.",
        ),
        Profile::Developer => (
            "release",
            "Fictional deployment issue — canary rollout of worker release v2.4 spiked p95 job latency after a schema migration; proposal was to scale out workers and push forward",
            "Halt the canary, roll back the worker image, and inspect query plans in staging before scaling infrastructure",
            "agree — halted the canary and rolled back the worker image",
            "it was right — p95 latency recovered in five minutes and staging query plans revealed a missing composite index, avoiding extra cluster spend (fictional example)",
            "J1 · pausing and reverting the canary stops user-facing latency immediately · J2 · no query plan or workload measurement shows that adding worker nodes fixes the bottleneck · J3 · keeping the additive migration intact while reverting application code preserves a clean rollback path · no similar record (starter example)",
            "Temporarily scaling worker replicas might absorb the backlog faster if the migration itself is already complete and cannot wait for a redeploy.",
            "Metrics proving the queue backlog is purely CPU-bound under normal query latency and rolling back code breaks compatibility with already-written rows.",
        ),
        Profile::Personal => (
            "selfhost",
            "Fictional deployment issue — upgrading a personal self-hosted notes container right before a weekend trip caused reverse-proxy health checks to flake",
            "Revert to the pinned container tag before leaving and test the upgrade locally next week instead of debugging remotely",
            "agree — reverted to the pinned container tag and deferred the upgrade",
            "it was right — the service stayed stable all weekend and testing next week uncovered a changed environment variable name in five minutes (fictional example)",
            "J1 · reverting to the previous container image is reversible in minutes and avoids fragile changes right before going offline · J2 · the health-check failure is not yet isolated, so troubleshooting in a hurry risks breaking backups · J4 · keeping the personal host predictable matters more than running the newest tag today · no similar record (starter example)",
            "Finishing the upgrade now would close a minor dependency update immediately instead of carrying a reminder into next week.",
            "An active security vulnerability in the pinned tag that requires patching before the service can remain reachable.",
        ),
    };
    format!(
        "---\n\
         kind: decision\n\
         tool: {tool}\n\
         by: claude-code · example-model · {today}\n\
         situation: {situation}\n\
         verdict: {verdict}\n\
         chosen: {chosen}\n\
         outcome: {outcome}\n\
         topic: deployment\n\
         ---\n\
         ## Basis\n\
         {basis}\n\n\
         ## Strongest counter\n\
         {counter}\n\n\
         ## What would change this\n\
         {flip}\n"
    )
}

fn profile_map_note(profile: Profile) -> &'static str {
    match profile {
        Profile::Basic => "No equipment is registered yet (`tools: []`). Build recurring workflows in `workshop/<name>/`, then register them under `tools/` via a proposal.",
        Profile::Developer => "Engineering profile: check metrics, staging evidence, and rollback paths before recommending rollouts; keep `self/facts/local-env.md` and `self/facts/private/` out of replies and diffs. No equipment is registered yet (`tools: []`).",
        Profile::Personal => "Personal profile: keep `self/facts/private/`, `self/facts/private.md`, and `self/memory/private/` out of replies and records; never initiate outward messages, bookings, or payments. No equipment is registered yet (`tools: []`).",
    }
}

fn render_pilot_map(
    profile: Profile,
    pilot_label: &str,
    by_prefix: &str,
    skills_prefix: &str,
    search_line: &str,
    berserk_line: &str,
    sortie_line: &str,
) -> String {
    format!(
        "# Entry Plug Map ({pilot_label} · {profile} profile)\n\n\
         This is the owner's standalone Base. You are the pilot, not the owner: the judgment is yours, the rules are the owner's, and the owner decides.\n\n\
         ## Run this first\n\
         - `plug status` — check index, Base, locks, worktree, and `.plug-off`. If it says PATTERN ORANGE, tell the owner before starting.\n\n\
         ## Base layout\n\
         - Rules: `self/RULES.md` (hard lines cannot be overruled; judgment rules may be disagreed with by naming the rule and why).\n\
         - Records: `self/records/<date>-<slug>.md` (`kind: decision` needs `tool`, `by`, `situation`, `verdict` + `## Basis`, `## Strongest counter`, `## What would change this`; `kind: note` for lightweight notes). Set `by` to `{by_prefix} · <model> · <date>`.\n\
         - Facts & style: `self/facts/`, `self/memory/`, `self/style.md`. Paths under `exclude:` in `plug.yaml` stay out of search and replies.\n\
         - Proposals: `proposals/pending/<date>-<slug>.md` (`target`, `base` from `plug hash <file>`, `from` + `## Change`, `## Why`, `## Strongest counter`).\n\
         - {skills_prefix}{note}\n\n\
         ## Writable vs protected\n\
         - Protected (read-only): `self/RULES.md`, `self/facts/**`, `self/style.md`, `plug.yaml`, registered `tools/**`.\n\
         - Free zones (unindexed, unprotected): `work/`, `workshop/`.\n\
         - Writable tracked paths: `self/records/`, `proposals/`.\n\n\
         ## Search and locks\n\
         - {search_line}\n\
         - {berserk_line}\n\
         - {sortie_line}\n\
         - `.plug-off`: when present or requested, skip Base lookups and records; protected paths stay locked.\n\n\
         ## Owner approval block (append to every proposal)\n\
         ```\n\
         {approval}\n\
         ```\n\n\
         ## Commands and replies\n\
         - `plug status`, `plug check`, `plug index`, `plug search <query>`, `plug review`.\n\
         - Open replies with the judgment (no boot state or file lists). End with what you did not look up and two concrete options.\n",
        profile = profile.name(),
        note = profile_map_note(profile),
        approval = OWNER_APPROVAL_BLOCK,
    )
}

fn render_claude_md(profile: Profile) -> String {
    render_pilot_map(
        profile,
        "Claude Code",
        "claude-code",
        "",
        "MCP `search(query | [q...], scope?, tool?, kind?, view?, history?, k?)`: default `scope=tools`; inspect hits with Read at `file#Lstart-Lend`.",
        "Berserk lock: `PreToolUse`, `permissions.deny`, and `pre-commit` block direct edits and commits to protected paths. Write a proposal instead; never set `KB_APPROVE` or `--no-verify`.",
        "Sortie lock: `PreToolUse` blocks outward actions (network writes, pushes, publishing, outbound MCP calls). Build locally and ask first.",
    )
}

fn render_agents_md(profile: Profile) -> String {
    render_pilot_map(
        profile,
        "Codex",
        "codex",
        "Skills mirror into `.agents/skills/<tool>/SKILL.md` once equipment is registered. ",
        "MCP server `entryplug` (`plug mcp`) exposes `search(query | [q...], scope?, tool?, kind?, view?, history?, k?)`; read cited line ranges directly.",
        "Berserk lock: `PreToolUse` (`plug gate pretool`, covering `apply_patch`, file edits, and shell writes) and `pre-commit` refuse edits and commits to protected paths. Write a proposal instead; never set `KB_APPROVE` or `--no-verify`.",
        "Sortie lock: `PreToolUse` blocks outward actions alongside Codex's own approval and sandbox settings. Build locally and ask first.",
    )
}

fn render_gemini_md(profile: Profile) -> String {
    format!(
        "# Entry Plug Map Overlay (Antigravity · {profile} profile)\n\n\
         Antigravity loads `AGENTS.md` and `GEMINI.md` together. Follow `AGENTS.md` everywhere except where this overlay differs.\n\n\
         ## Pilot specifics\n\
         - Set `by` in records to `antigravity · <model> · <date>`, never `codex`.\n\
         - Boot: `SessionStart` runs `plug status` via `.agents/plugins/entryplug/`; report PATTERN ORANGE before working.\n\
         - Search: call the `search` tool on workspace MCP server `entryplug_entryplug`.\n\
         - Skills: mirrored in `.agents/skills/<tool>/SKILL.md`; never auto-invoke manuals with `disable-model-invocation: true`.\n\
         - Locks & hooks: `PreToolUse` enforces sortie and worktree berserk locks alongside `pre-commit`; `PostToolUse` hot-indexes records; `PreInvocation` handles prompt hints and verified handoffs (`plug handoff`).\n\
         - Proposals: `plug apply` refuses agent environments; approval stays in the owner's terminal.\n\
         - {note}\n\n\
         ## Differences to keep in mind\n\
         - No dedicated compaction hook event: rely only on verified PreInvocation context or the native summary, never infer authority from the newest record.\n\
         - No Stop-hook record reminder: write decision records unprompted when a judgment is made.\n",
        profile = profile.name(),
        note = profile_map_note(profile),
    )
}

fn render_readme(profile: Profile, record_rel: &str) -> String {
    let profile_files = match profile {
        Profile::Basic => format!(
            "| `{}` | starter checkable facts (indexed; edit with real constraints) |\n\
             | `self/facts/private/README.md` | excluded private-facts boundary (unindexed, still protected) |",
            profile.facts_file(),
        ),
        Profile::Developer => format!(
            "| `{}` | synthetic stack and release facts (indexed; edit for your system) |\n\
             | `self/facts/private/README.md` · `self/facts/local-env.md` | excluded private facts (unindexed, gitignored locally, still protected) |",
            profile.facts_file(),
        ),
        Profile::Personal => format!(
            "| `{}` | non-sensitive personal context (indexed; edit with your constraints) |\n\
             | `self/facts/private/README.md` · `self/facts/private.md` | excluded private facts (unindexed, gitignored locally, still protected) |\n\
             | `self/memory/private/README.md` | excluded private-memory boundary (unindexed, gitignored locally) |",
            profile.facts_file(),
        ),
    };
    let preset_notes = match profile {
        Profile::Basic => "Minimal general-purpose Base: standard 5-rule sortie lock, 30-day decision outcome window, weekly review cadence, and `self/facts/private/` excluded from indexing.",
        Profile::Developer => "Engineering Base: adds package/deploy/infra publish rules (`cargo publish`, `npm publish`, `docker push`, `kubectl`, `terraform`, `helm`), 14-day outcome window, deploy/migration prompt hint, and excluded `self/facts/local-env.md`.",
        Profile::Personal => "High-privacy personal Base: broadens MCP outbound guardrails (messages, bookings, transfers, deletes), 14-day review cadence, commitment prompt hint, and excludes private facts (`private.md`, `contacts.md`, `finance.md`, `health.md`) plus `self/memory/private/**`.",
    };
    format!(
        "# Entry Plug Base ({profile} profile)\n\n\
         Standalone Entry Plug workspace pinned to `entryplug {version}` (`shape_version: 2`).\n\
         {preset_notes}\n\n\
         No `.git` repository, SQLite index, or pilot hooks were created yet so you can review and edit your rules first.\n\n\
         ## Minimal files\n\n\
         | path | purpose |\n\
         |---|---|\n\
         | `plug.yaml` | single config file: paths, outbound sortie rules, protected globs, and `exclude:` |\n\
         | `self/RULES.md` · `self/style.md` | starter hard lines, judgment rules, and reply style (protected) |\n\
         {profile_files}\n\
         | `{record_rel}` | minimal synthetic deployment decision record with `chosen` and `outcome` |\n\
         | `CLAUDE.md` · `AGENTS.md` · `GEMINI.md` | pilot maps for Claude Code, Codex, and Antigravity |\n\
         | `.gitignore` · `.gitattributes` · `.plug-private` | local ignores, LF line endings for stable hashes, private workspace marker |\n\
         | `proposals/pending/` · `work/` · `workshop/` | refit-request queue and writable, unindexed free zones |\n\n\
         ## Setup commands\n\n\
         Settle `self/RULES.md`, `self/style.md`, `self/facts/`, and `plug.yaml` **before** running `plug init` (after `plug init`, those paths are locked against direct pilot edits and commits).\n\n\
         ```sh\n\
         git init\n\
         git add -A\n\
         git commit -m \"Initialize Base\"\n\
         plug init --pilot claude-code   # or codex, antigravity, both, all\n\
         git add -A\n\
         git commit -m \"Wire pilot hooks\"\n\
         plug index\n\
         plug status\n\
         plug check\n\
         ```\n\n\
         After wiring a pilot, run `plug check --contact <pilot>` to verify all four layers (Codex also asks you to trust hooks once in an interactive `codex` session).\n\n\
         ## Privacy choices\n\n\
         - **Standalone & private**: keep this folder separate from the public `entryplug` machine repo (`.plug-private` marks this boundary). Use local-only git or a private remote.\n\
         - **Excluded from search (`exclude:` in `plug.yaml`)**: visibility-only switch — excluded files never enter `.kb/state.sqlite`, `index.md`, or MCP search, while `self/facts/**` stays protected by the berserk lock.\n\
         - **Gitignored vs versioned**: `.gitignore` keeps `.kb/`, mirrored skills, `.plug-off`, and local private facts off remotes by default. Remove a private-file ignore line only if you want it tracked inside a private encrypted repo.\n\
         - **Temporary soft-gate bypass (`.plug-off`)**: creating `.plug-off` pauses the sortie lock, compaction pin, and Stop reminder without ever relaxing protection on `self/RULES.md`, `self/facts/**`, `self/style.md`, or `plug.yaml`.\n\
         - **Credentials**: never store raw API keys, passwords, or private keys in Markdown files.\n",
        profile = profile.name(),
        version = util::VERSION,
    )
}

fn workspace_files(profile: Profile, today: NaiveDate) -> Vec<(String, String)> {
    let today_iso = today.format("%Y-%m-%d").to_string();
    let ym = today.format("%Y-%m").to_string();
    let next_year = today.year() + 1;
    let record_rel = format!("self/records/{}-{}.md", today_iso, profile.record_slug());
    let mut files = vec![
        ("README.md".into(), render_readme(profile, &record_rel)),
        ("plug.yaml".into(), render_plug_yaml(profile)),
        (".gitignore".into(), render_gitignore(profile)),
        (".gitattributes".into(), GITATTRIBUTES.into()),
        (".plug-private".into(), render_private_marker(profile)),
        ("CLAUDE.md".into(), render_claude_md(profile)),
        ("AGENTS.md".into(), render_agents_md(profile)),
        ("GEMINI.md".into(), render_gemini_md(profile)),
        ("self/RULES.md".into(), render_rules(profile, &today_iso, &ym, next_year)),
        ("self/style.md".into(), render_style(profile)),
        (profile.facts_file().into(), render_facts(profile, &ym)),
        ("self/facts/private/README.md".into(), render_private_facts_readme(profile)),
        (record_rel, render_example_record(profile, &today_iso)),
        ("proposals/pending/.gitkeep".into(), String::new()),
        ("work/README.md".into(), "# work/\n\nProducts land here. Freely writable.\n".into()),
        ("workshop/README.md".into(), "# workshop/\n\nDrafts before registration. Freely writable.\n".into()),
    ];
    match profile {
        Profile::Basic => {}
        Profile::Developer => {
            files.push(("self/facts/local-env.md".into(), render_local_env_fact(&ym)));
        }
        Profile::Personal => {
            files.push(("self/facts/private.md".into(), render_personal_private_fact(&ym)));
            files.push(("self/memory/private/README.md".into(), render_private_memory_readme()));
        }
    }
    files
}

fn scaffold(target: &Path, profile: Profile) -> Result<(), String> {
    validate_target(target)?;
    fs::create_dir_all(target)
        .map_err(|e| format!("cannot create '{}': {}", util::posix_str(target), e))?;
    for (rel, content) in workspace_files(profile, util::today()) {
        use std::io::Write;
        let path=target.join(&rel);
        fs::create_dir_all(path.parent().unwrap()).map_err(|e|e.to_string())?;
        fs::File::create_new(path).and_then(|mut f|f.write_all(content.replace("\r\n","\n").as_bytes()))
            .map_err(|e|format!("failed to create {rel}: {e}"))?;
    }
    Ok(())
}

fn format_summary(target: &Path, profile: Profile) -> String {
    let shown = util::posix_str(target);
    let cd_step = if target == Path::new(".") {
        "Stay in this directory and review README.md.".to_string()
    } else if shown.contains(' ') {
        format!("cd \"{}\"", shown)
    } else {
        format!("cd {}", shown)
    };
    let (excluded_files, excluded_note) = match profile {
        Profile::Basic => (
            "self/facts/private/README.md (excluded)",
            "self/facts/private/ (and self/facts/private.md)",
        ),
        Profile::Developer => (
            "self/facts/private/README.md · self/facts/local-env.md (excluded)",
            "self/facts/private/, self/facts/local-env.md, self/facts/credentials-notes.md",
        ),
        Profile::Personal => (
            "self/facts/private/README.md · self/facts/private.md · self/memory/private/README.md (excluded)",
            "self/facts/private/, self/facts/private.md, contacts/finance/health, self/memory/private/",
        ),
    };
    format!(
        "created {profile} workspace at {shown} (entryplug {version})\n\n\
         minimal files:\n\
           plug.yaml · self/RULES.md · self/style.md · {facts}\n\
           {excluded_files} · self/records/ (fictional deployment example)\n\
           CLAUDE.md · AGENTS.md · GEMINI.md · README.md\n\
           .gitignore · .gitattributes · .plug-private · proposals/pending/ · work/ · workshop/\n\n\
         next steps (no .git or pilot hooks were created):\n\
           1. {cd_step}\n\
           2. Review and edit self/RULES.md, self/style.md, self/facts/, and plug.yaml before locking.\n\
           3. git init\n\
              git add -A\n\
              git commit -m \"Initialize Base\"\n\
           4. plug init --pilot claude-code   # or codex, antigravity, both, all\n\
              git add -A\n\
              git commit -m \"Wire pilot hooks\"\n\
           5. plug index\n\
              plug status\n\
              plug check\n\n\
         privacy choices:\n\
           - Standalone private Base (.plug-private): keep separate from public entryplug; use local git or a private remote.\n\
           - Excluded from search (`exclude:`): {excluded_note} stay out of .kb/state.sqlite and MCP search while self/facts/** stays protected.\n\
           - Local private files are gitignored by default; remove an ignore line only if you want them tracked in a private repo.\n\
           - Create `.plug-off` only to pause soft gates temporarily (protected files stay locked).",
        profile = profile.name(),
        version = util::VERSION,
        facts = profile.facts_file(),
    )
}

pub fn run(args: &[String]) -> i32 {
    let parsed = match parse_args(args) {
        Ok(ParseOutcome::Help) => {
            println!("{USAGE}");
            return 0;
        }
        Ok(ParseOutcome::Run(p)) => p,
        Err(msg) => {
            eprintln!("{msg}");
            return 1;
        }
    };
    let target = clean_target(&parsed.target_raw);
    if let Err(msg) = scaffold(&target, parsed.profile) {
        eprintln!("new: {msg}");
        return 1;
    }
    println!("{}", format_summary(&target, parsed.profile));
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::check;
    use crate::config;
    use crate::store::{
        index,
        search::{self, SearchOpts},
    };
    use regex::Regex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static CTR: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let id = CTR.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("ep-new-test-{}-{}-{}", tag, std::process::id(), id));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn svec(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    fn has_cjk(s: &str) -> bool {
        s.chars().any(|c| {
            matches!(
                c,
                '\u{3000}'..='\u{30FF}'
                    | '\u{3400}'..='\u{4DBF}'
                    | '\u{4E00}'..='\u{9FFF}'
                    | '\u{F900}'..='\u{FAFF}'
                    | '\u{FF00}'..='\u{FFEF}'
            )
        })
    }

    #[test]
    fn parse_args_handles_valid_and_invalid_forms() {
        assert_eq!(
            parse_args(&svec(&["my-base"])),
            Ok(ParseOutcome::Run(NewArgs { target_raw: "my-base".into(), profile: Profile::Basic }))
        );
        assert_eq!(
            parse_args(&svec(&["my-base", "--profile", "developer"])),
            Ok(ParseOutcome::Run(NewArgs { target_raw: "my-base".into(), profile: Profile::Developer }))
        );
        assert_eq!(
            parse_args(&svec(&["--profile", "personal", "my-base"])),
            Ok(ParseOutcome::Run(NewArgs { target_raw: "my-base".into(), profile: Profile::Personal }))
        );
        assert_eq!(
            parse_args(&svec(&["my-base", "--profile=basic"])),
            Ok(ParseOutcome::Run(NewArgs { target_raw: "my-base".into(), profile: Profile::Basic }))
        );
        assert_eq!(
            parse_args(&svec(&["--profile", "developer", "--", "-weird"])),
            Ok(ParseOutcome::Run(NewArgs { target_raw: "-weird".into(), profile: Profile::Developer }))
        );
        assert_eq!(parse_args(&svec(&["--help"])), Ok(ParseOutcome::Help));
        for bad in [
            &[][..],
            &["--profile", "basic"],
            &["my-base", "--profile"],
            &["my-base", "--profile", "unknown"],
            &["my-base", "--profile", "basic", "--profile", "personal"],
            &["my-base", "--unknown"],
            &["a", "b"],
            &["   "],
        ] {
            assert!(parse_args(&svec(bad)).is_err(), "expected error for {:?}", bad);
        }
    }

    #[test]
    fn all_profiles_pass_config_index_check_and_exclusions() {
        let base = temp_dir("profiles");
        for profile in [Profile::Basic, Profile::Developer, Profile::Personal] {
            let ws = base.join(profile.name());
            let ws_s = ws.to_string_lossy().to_string();
            assert_eq!(run(&svec(&[&ws_s, "--profile", profile.name()])), 0);

            for absent in [".git", ".kb", ".claude", ".codex", ".agents", ".mcp.json", ".plug-off"] {
                assert!(!ws.join(absent).exists(), "{} should not create {}", profile.name(), absent);
            }
            for must in [
                "README.md",
                "plug.yaml",
                ".gitignore",
                ".gitattributes",
                ".plug-private",
                "CLAUDE.md",
                "AGENTS.md",
                "GEMINI.md",
                "self/RULES.md",
                "self/style.md",
                profile.facts_file(),
                "self/facts/private/README.md",
                "proposals/pending/.gitkeep",
                "work/README.md",
                "workshop/README.md",
            ] {
                let p = ws.join(must);
                assert!(p.is_file(), "{} missing {}", profile.name(), must);
                let txt = fs::read_to_string(&p).unwrap();
                assert!(!txt.contains("\r\n"), "{} {} contains CRLF", profile.name(), must);
                assert!(!has_cjk(&txt), "{} {} contains CJK", profile.name(), must);
            }

            let yml = fs::read_to_string(ws.join("plug.yaml")).unwrap();
            assert!(yml.contains(&format!("machine: entryplug {}", util::VERSION)));

            let cfg = config::load(&ws).expect("generated plug.yaml must load");
            assert!(cfg.machine_ok() && cfg.shape_ok() && !cfg.plug_off());
            assert_eq!(cfg.language, "English");
            assert_eq!(cfg.numbers_rel, "self/numbers.md");
            assert!(cfg.tools.is_empty());

            // Every outbound and prompt_hints regex compiles, and shell rules cover all 3 pilots.
            for r in &cfg.outbound {
                let tre = Regex::new(&r.tool).expect("valid outbound tool regex");
                if !r.match_re.is_empty() {
                    Regex::new(&r.match_re).expect("valid outbound match regex");
                }
                if tre.is_match("Bash") {
                    for sh in ["PowerShell", "shell", "run_command", "send_command_input"] {
                        assert!(tre.is_match(sh), "{} shell rule missing {}", profile.name(), sh);
                    }
                }
            }
            for h in &cfg.prompt_hints {
                Regex::new(&h.pattern).expect("valid prompt_hint regex");
            }
            let outbound_hits = |tool: &str, cmd: &str| {
                cfg.outbound.iter().any(|r| {
                    Regex::new(&r.tool).unwrap().is_match(tool)
                        && (r.match_re.is_empty() || Regex::new(&r.match_re).unwrap().is_match(cmd))
                })
            };
            assert!(outbound_hits("Bash", "curl -X POST https://example.invalid/send"));
            assert!(outbound_hits("send_command_input", "git push origin main"));
            assert!(outbound_hits("mcp__mail__send_email", "{}"));

            // Excluded private facts never enter walk() or search, yet self/facts/** stays protected.
            let (policy, _) = cfg.head_policy();
            assert!(config::is_protected(&policy, "self/RULES.md"));
            assert!(config::is_protected(&policy, "plug.yaml"));
            assert!(config::is_protected(&policy, "self/facts/private/README.md"));
            assert!(!config::is_protected(&policy, "work/README.md"));
            assert!(!config::is_protected(&policy, "workshop/README.md"));
            assert!(cfg.is_excluded("self/facts/private/README.md"));

            let canary = ws.join("self/facts/private/canary.md");
            util::write_lf(&canary, "# Private note\n\nUNINDEXEDPRIVATEZ89CANARYTOKEN41\n").unwrap();
            let walked: Vec<String> = config::walk(&cfg).into_iter().map(|w| w.rel).collect();
            assert!(!walked.iter().any(|r| r.contains("private") || r.contains("local-env")));

            let stats = index::build(&cfg, true, false).expect("index generated workspace");
            assert!(stats.total_docs >= 4);

            let chk = check::check_repo(&cfg, false, false, true);
            assert!(chk.errors.is_empty(), "{} check errors: {:?}", profile.name(), chk.errors);
            let non_hook: Vec<_> = chk.warnings.iter().filter(|w| w.code != "hook").collect();
            assert!(non_hook.is_empty(), "{} unexpected warnings: {:?}", profile.name(), non_hook);
            assert!(chk.numbers.contains("| four elements present | 1/1 |"));
            assert!(!chk.numbers.contains("unanswered 1") && chk.numbers.contains("outcome pending 0"));

            let hit = search::search(
                &cfg,
                &SearchOpts { queries: vec!["deployment".into()], scope: "tools".into(), check_stale: false, ..Default::default() },
            )
            .expect("search deployment");
            assert!(hit.rows.iter().any(|r| r.file.starts_with("self/records/")));

            let res = search::search(
                &cfg,
                &SearchOpts { queries: vec!["UNINDEXEDPRIVATEZ89CANARYTOKEN41".into()], scope: "all".into(), check_stale: false, ..Default::default() },
            )
            .expect("search excluded canary");
            assert_eq!(res.total, 0, "{} leaked excluded private fact", profile.name());
            let conn=crate::store::open_ro(&cfg.index_path()).unwrap();
            let count:i64=conn.query_row("SELECT count(*) FROM passage_text WHERE body LIKE '%UNINDEXEDPRIVATEZ89CANARYTOKEN41%'",[],|r|r.get(0)).unwrap();
            assert_eq!(count,0);
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn presets_have_meaningful_differences() {
        let base = temp_dir("diff");
        let dirs = [
            (Profile::Basic, base.join("basic")),
            (Profile::Developer, base.join("developer")),
            (Profile::Personal, base.join("personal")),
        ];
        for (p, d) in &dirs {
            scaffold(d, *p).unwrap();
        }
        let cfg_b = config::load(&dirs[0].1).unwrap();
        let cfg_d = config::load(&dirs[1].1).unwrap();
        let cfg_p = config::load(&dirs[2].1).unwrap();

        assert_eq!((cfg_b.outcome_days, cfg_d.outcome_days, cfg_p.outcome_days), (30, 14, 30));
        assert_eq!((cfg_b.review_interval_days, cfg_d.review_interval_days, cfg_p.review_interval_days), (7, 7, 14));
        assert!(cfg_b.prompt_hints.is_empty());
        assert_eq!(cfg_d.prompt_hints.len(), 1);
        assert_eq!(cfg_p.prompt_hints.len(), 1);

        let hits = |cfg: &config::Config, tool: &str, cmd: &str| {
            cfg.outbound.iter().any(|r| {
                Regex::new(&r.tool).unwrap().is_match(tool)
                    && (r.match_re.is_empty() || Regex::new(&r.match_re).unwrap().is_match(cmd))
            })
        };
        assert!(!hits(&cfg_b, "Bash", "cargo publish"));
        assert!(hits(&cfg_d, "Bash", "cargo publish"));
        assert!(hits(&cfg_d, "run_command", "kubectl apply -f app.yaml"));
        assert!(!hits(&cfg_b, "mcp__calendar__invite", "{}"));
        assert!(hits(&cfg_p, "mcp__calendar__invite", "{}"));

        assert!(!dirs[0].1.join("self/facts/local-env.md").exists());
        assert!(dirs[1].1.join("self/facts/local-env.md").is_file());
        assert!(cfg_d.is_excluded("self/facts/local-env.md"));
        assert!(dirs[2].1.join("self/facts/private.md").is_file());
        assert!(dirs[2].1.join("self/memory/private/README.md").is_file());
        assert!(cfg_p.is_excluded("self/memory/private/README.md"));
        assert!(cfg_p.is_excluded("self/facts/finance.md"));
        assert!(!cfg_b.is_excluded("self/facts/finance.md"));

        let rules: Vec<String> = dirs.iter().map(|(_, d)| fs::read_to_string(d.join("self/RULES.md")).unwrap()).collect();
        assert!(rules[0] != rules[1] && rules[1] != rules[2] && rules[0] != rules[2]);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn refuses_nonempty_or_file_paths_and_allows_empty_dir() {
        let base = temp_dir("paths");

        let empty_dir = base.join("empty");
        fs::create_dir(&empty_dir).unwrap();
        assert_eq!(run(&svec(&[&empty_dir.to_string_lossy()])), 0);
        assert!(empty_dir.join("plug.yaml").is_file());
        assert_eq!(run(&svec(&[&empty_dir.to_string_lossy()])), 1);

        let hidden_only = base.join("hidden");
        fs::create_dir(&hidden_only).unwrap();
        fs::write(hidden_only.join(".keep"), "").unwrap();
        assert_eq!(run(&svec(&[&hidden_only.to_string_lossy()])), 1);
        assert!(!hidden_only.join("plug.yaml").exists());

        let file_path = base.join("existing-file");
        fs::write(&file_path, "keep-me").unwrap();
        assert_eq!(run(&svec(&[&file_path.to_string_lossy()])), 1);
        assert_eq!(fs::read_to_string(&file_path).unwrap(), "keep-me");

        assert_eq!(run(&svec(&["sub/.."])), 1);
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    fn make_dir_symlink(src: &Path, dst: &Path) -> io::Result<()> {
        std::os::unix::fs::symlink(src, dst)
    }

    #[cfg(windows)]
    fn make_dir_symlink(src: &Path, dst: &Path) -> io::Result<()> {
        std::os::windows::fs::symlink_dir(src, dst)
    }

    #[test]
    fn refuses_symlink_paths_including_trailing_slash_and_dangling() {
        let base = temp_dir("symlink");
        let real_empty = base.join("real-empty");
        fs::create_dir(&real_empty).unwrap();
        let link = base.join("link-to-empty");
        if let Err(e) = make_dir_symlink(&real_empty, &link) {
            if cfg!(windows) && (e.kind() == io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(1314)) {
                let _ = fs::remove_dir_all(&base);
                return;
            }
            panic!("failed to create test symlink: {}", e);
        }

        assert_eq!(run(&svec(&[&link.to_string_lossy()])), 1);
        let trailing = format!("{}/", util::posix_str(&link));
        assert_eq!(run(&svec(&[&trailing])), 1);
        let dot_tail = format!("{}/.", util::posix_str(&link));
        assert_eq!(run(&svec(&[&dot_tail])), 1);
        assert!(fs::read_dir(&real_empty).unwrap().next().is_none());

        let missing = base.join("does-not-exist");
        let dangling = base.join("dangling-link");
        make_dir_symlink(&missing, &dangling).unwrap();
        assert_eq!(run(&svec(&[&dangling.to_string_lossy()])), 1);
        assert!(!missing.exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn summary_and_readme_document_setup_and_privacy() {
        let base = temp_dir("docs");
        let ws = base.join("ws");
        scaffold(&ws, Profile::Basic).unwrap();
        let readme = fs::read_to_string(ws.join("README.md")).unwrap();
        let summary = format_summary(&ws, Profile::Basic);
        for doc in [&readme, &summary] {
            for term in ["git init", "plug init --pilot", "plug index", "plug status", "plug check", "exclude:", ".plug-private", ".plug-off"] {
                assert!(doc.contains(term), "missing '{}' in:\n{}", term, doc);
            }
        }
        let _ = fs::remove_dir_all(&base);
    }
}
