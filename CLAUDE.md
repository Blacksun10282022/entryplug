# Working on Entry Plug

This public repository contains the Rust machine. Keep private content, paths, identifiers and credentials out.
Use disposable copies of `example-en/` and `example-tool/` for every local experiment.

## Build and verify

- Run `cargo test --locked --offline` and `cargo build --release --locked --offline` with cached dependencies.
- Use the binary in `target/release/` for smoke tests. Run `plug --help` for the current commands.
- `tests/integration.rs` runs C0–C4, the public gold set and the English example. Recovery cases live in
  `tests/integration/recovery.rs`. Document the reason for each test change.
- Keep the code budgets, English surfaces and privacy checks in `tests/ratchets_and_noleak.rs` green.
  A local test run cannot certify installation in a pilot. Report live checks separately.

## Boundaries

- Keep domain logic in equipment. Lexical search remains the offline default.
  Vector and hybrid modes are explicit opt-ins. Keep encoding in the trusted local helper,
  outside the content workspace. Never select executables from content or download weights at runtime.
  Apply the same visibility rules to every mode and expose any fallback to lexical results.
- Preserve the on-disk vocabulary in `docs/SHAPES.md`. Aliases are additive. A required field change needs
  a new shape version and a migration. Keep Chinese keys and English aliases compatible.
- Gate decisions apply at the tool boundary. Preserve committed policy, worktree protection and outbound checks.
  Never rewrite tool input or inject search results or entire rules at boot. Stop may remind and always
  exits zero. When `logs` is configured, Stop also syncs local transcripts and refreshes an existing
  index. It skips sync in linked worktrees and does nothing with `.plug-off`.
- Keep command help in `src/usage.txt`. Map checks read the same command names. Keep dispatch in `src/main.rs`.
- Read `docs/DECISIONS.md` for design history. Record new design decisions there. Keep public prose in English
  except for translated material and the bilingual examples.
