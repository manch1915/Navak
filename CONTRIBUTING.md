# Contributing to Navak

Navak is a lightweight desktop client for coding agents. Its Windows application uses GPUI.
The Linux and macOS Codex betas use GTK and AppKit. The installation guides
describe which features are available on each system. [Platform support](docs/user/en/unix-desktop.md)

## Build and check

You need the Rust toolchain from `rust-toolchain.toml`, plus `just` and
`cargo-deny` (`cargo install just cargo-deny --locked`).

| Command | What it does |
|---|---|
| `just check` | format check, clippy and the offline tests; run before every commit |
| `just test` | offline tests only |
| `just deny` | license and advisory check of dependencies |
| `just run paths` | run the console client |

`just live` runs tests against a real `claude` and uses your subscription;
CI does not run it and you do not need it for a pull request.

Set `NAVAK_HOME=<folder>` to keep settings, data and logs of a test run in one
throwaway folder.

## Code expectations

The Windows tray integration tests register a real icon in the notification area. The CI runner uses a disposable desktop for `cargo test --locked -p navak-engine --test tray -- --include-ignored --test-threads=1`. Use a disposable Windows account or VM for that command.

Run `pwsh -File scripts/check-conpty-throughput.ps1 -Profile release` to check the terminal's 50 MB throughput budget. Use `-Profile debug` for the development build. CI runs each profile on a dedicated Windows runner and checks both the system ConPTY and the version shipped with Navak. The regular test suite checks the 50 MB scrollback and memory bounds.

- Stable Rust, edition 2024. Formatting and `clippy -D warnings` must be clean.
- No `unwrap()` or `expect()` outside tests and `main`. Library crates return
  typed errors (`thiserror`); the binary may use `anyhow` at its edge.
- `unsafe` only in crates that wrap Windows APIs, each block with a
  `// SAFETY:` comment.
- Keep modules small and single-purpose. Public APIs are documented.
- Every new feature comes with a test. A bug fix comes with a test that fails
  before the fix and passes after it.
- Comments explain why, not what. Code and comments are in English.
- Think of speed and memory as a feature: do not hold things in memory "just in
  case", never block the UI thread, virtualize long lists. For an optimization, measure the same workload before and after the change.
- A new dependency needs a reason: check its license (it must be allowed by
  `deny.toml`), recent activity and size, and explain it in the pull request.
- Secrets never go into the repository, logs, command-line arguments or test
  fixtures. Anything that acts on the user's behalf outside the machine goes
  through the Outbox and waits for confirmation.

## Commits and pull requests

- Conventional Commits in English: `feat(engine): hibernate idle sessions`,
  `fix(app): keep focus after closing the palette`. The body says why, not
  what the diff already shows.
- Branches: `feat/<short-name>` or `fix/<short-name>`.
- One logical change per pull request; fill in the template and list how you
  checked it.
- Documentation for users lives in `docs/user` (Russian today; translations
  are welcome).

Report security problems privately, as described in `SECURITY.md`. By taking
part you agree to follow the `CODE_OF_CONDUCT.md`. Contributions are licensed
under Apache-2.0, like the rest of the project.
