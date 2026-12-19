# Navak command-line reference

After installation, `navak` is on your `PATH`. The CLI and the window use the same engine, sessions, message queue and Outbox. Run `navak --help` or `navak <command> --help` for the supported options.

Most commands start the engine if needed. Add `--no-autostart` to return an error if the engine is stopped. You can identify a session by its full ID or a unique prefix such as `ab12`. Many commands support `--json` for scripts. The examples use a fictional project. Replace sample IDs and placeholders in angle brackets with your own values.

## First commands

```powershell
navak paths           # Settings, data and log locations
navak doctor          # Claude Code path, version and sign-in status
navak engine status   # Engine version, uptime, sessions, limits and memory
navak sessions        # Recent sessions
```

`navak doctor` returns exit code 1 if it cannot find the CLI or the account is signed out. `navak doctor --json` prints the report as JSON.

## Engine

```powershell
navak engine start                         # Start in the background if needed
navak engine start --foreground            # Show warnings here. Ctrl+C stops the engine
navak engine stop                          # Shut down gracefully and put sessions to sleep
navak engine status
navak engine autostart on                  # Other choices are off and status
navak engine prepare-update --turn-wait 30 # Allow active turns 30 seconds to finish
navak engine events --count 5              # One JSON event per line. Ctrl+C stops the stream
```

Autostart applies at Windows sign-in. During update preparation, the engine stops accepting new turns.

## Sessions

```powershell
navak new --cwd C:\Projects\demo-shop "Find the cause of the failing checkout test"
navak new --agent codex --cwd C:\Projects\demo-shop --preset read-only "Describe the project structure"
navak new --cwd C:\Projects\demo-shop --worktree --title "Orders page" "Add an orders page"
navak sessions --project demo-shop --state idle
navak sessions --archived --limit 50
navak summaries --view all --order created   # The window's session list, in pages
navak send ab12 "Now add a test"
navak send ab12 --attach .\shot.png "What's wrong with this screen?"
navak send ab12 --steer "Stay on this file"
navak attach ab12                            # Watch the session and send input. Ctrl+C detaches
navak transcript ab12 --limit 20             # Read backward from the end, in pages
navak watch ab12                             # Receive numbered events, including missed events after reconnect
```

For `navak new`, choose `--agent claude|codex`, `--cwd`, `--model` and `--effort low|medium|high|xhigh|max`. Claude Code accepts `--mode default|accept-edits|plan|auto|bypass`. Codex accepts `--preset read-only|auto|full-access`. Other options include `--background`, `--title`, `--mcp-profile` and `--worktree` with `--slug`, `--base`, `--copy` or `--link`. Use `--follow` to follow the reply to the first message. This is the default when output goes to a terminal. Use `--no-follow` to return as soon as the message is queued.

| Command | Effect |
| --- | --- |
| `navak interrupt ab12 [--resume-queue]` | Stop the active turn. By default the queue pauses. |
| `navak queue ab12`, `navak queue ab12 resume` | Inspect or resume the queue. |
| `navak queue edit 3 "New text"`, `navak queue move 3 0`, `navak queue cancel 3`, `navak queue steer 3` | Edit, move, cancel or steer queued message 3 into the current turn. |
| `navak configure ab12 --model sonnet --effort high --mode plan --mcp-profile web` | Update session settings. A running session applies supported changes immediately and the rest at its next start. |
| `navak settings ab12` | Show saved settings and the running process's settings. |
| `navak models claude`, `navak modes codex` | List the agent's models or permission modes. |
| `navak commands ab12 [--all]` | List commands and skills, as in the `/` menu. |
| `navak sleep ab12` | Stop the process. The next message wakes the session. |
| `navak kill ab12` | Terminate the processes immediately and pause the queue. |
| `navak pin ab12`, `navak unpin ab12` | Pin or unpin the session. |
| `navak archive ab12`, `navak unarchive ab12` | Archive or restore the session. |
| `navak rename ab12 "New title"`, `navak rename ab12` | Set a title or restore automatic naming. |
| `navak read ab12` | Mark the last completed turn as read. |
| `navak rm ab12` | Remove the session from Navak. The agent's transcript stays on disk. |
| `navak handoff ab12 --to codex` | Show the handoff summary. Add `--yes` to create the receiving session. |
| `navak ps` | Show memory used by the engine and live session processes. |
| `navak history rescan` | Reread agent history from disk. |

`navak chat` talks directly to Claude Code and works without the engine. Options include `--cwd`, `--model`, `--effort`, `--mode`, `--resume <id>` with `--fork`, `--no-mcp` and `--no-settings`.

## Agent requests

```powershell
navak requests                            # List requests waiting for your answer
navak request-input <request>             # Show the full tool input as JSON
navak answer <request> --allow
navak answer <request> --allow-session
navak answer <request> --deny --message "Leave migrations alone"
navak answer <request> --cancel           # Deny and stop the turn
navak answer <request> --allow --remember project
```

For questions, pass `--answer "QUESTION=OPTION"` once per answer, or use `--answers-json`. For a plan, `--allow` approves it.

## Rules and Outbox

```powershell
navak rules list
navak rules save .\my-rules.toml
navak rules test --command "git push origin main"
navak rules test --agent codex --command "cargo build" --session ab12
navak rules delete <rule-id>

navak outbox list --state pending
navak outbox show <id>
navak outbox approve <id>                       # Preview the entry
navak outbox approve <id> --yes --revision 2    # Approve the revision you reviewed
navak outbox reject <id>
navak outbox retry <id> --yes --may-have-left   # Retry after checking whether it already went out
```

The rule tester evaluates a command without running it. Before retrying an Outbox entry, check its destination for an earlier delivery. [Permissions, rules and Outbox](permissions-and-outbox.md)

## Code, files, terminal and review

```powershell
navak git status ab12
navak git diff ab12 --staged
navak git apply ab12 src/cart.rs --hunk 2 --action stage
navak git apply ab12 src/cart.rs --action discard --yes
navak git commit ab12 -m "fix: cart total"
navak git branches ab12
navak git switch ab12 feature/orders
navak git branch ab12 feature/refund --start main

navak files list ab12 src
navak files read ab12 src/cart.rs --page
navak files watch ab12 src

navak term open ab12 --shell powershell
navak term input <terminal> "dir"
navak term show <terminal> --history 50
navak term close <terminal>

navak worktree list
navak worktree create C:\Projects\demo-shop --slug refunds
navak worktree remove C:\Projects\demo-shop-wt1 --dry-run

navak review ab12                          # Estimate usage
navak review ab12 --yes --first codex      # Start the review
```

`--action discard --yes` discards the selected local changes. The `navak git` subcommands operate on the local repository. [Working with code](code.md)

## Schedules, search, limits, MCP and providers

```powershell
navak schedule list
navak schedule add --name "Morning report" --cron "0 9 * * 1-5" --zone UTC --cwd C:\Projects\demo-shop --prompt "Prepare the report" --off
navak schedule enable 1
navak schedule run 1
navak schedule runs --task 1 --limit 5
navak schedule import                  # Preview Claude Desktop tasks. --yes imports them disabled

navak search "build failure" --agent codex --from 2026-11-01 --limit 10
navak search --status
navak search --rebuild

navak limits

navak mcp status
navak mcp profiles
navak mcp logs --server docs --failures -n 10
navak mcp reload
navak mcp import --dry-run
navak mcp import-claude --dry-run      # Preview Claude Code and Codex servers. Omit --dry-run to import
navak mcp secret set github GITHUB_TOKEN  # Enter the value at the hidden prompt
navak mcp secret ls

navak providers list
```

For provider commands and MCP setup, see [Providers](providers.md) and [Scheduling and services](automation.md).

## Exit codes and secrets

On failure the CLI writes a message to standard error and returns a nonzero exit code. Provider keys and MCP secrets are read at a hidden prompt or from standard input. Keep secret values out of command arguments.

The project verification record covers redirected input. Interactive checks of `Ctrl+C` in `navak chat` and `navak attach` and hidden secret entry in a real console are still outstanding.
