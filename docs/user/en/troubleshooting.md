# Troubleshooting

## The engine is disconnected

The engine owns sessions and runs agents. The window reconnects automatically once the engine responds.

1. Run `navak engine start`, then `navak engine status`. Status shows the version, uptime, sessions, limits and memory.
2. For startup diagnostics, run `navak engine start --foreground` in a terminal. Warnings appear there. `Ctrl+C` stops that engine.
3. If a previous engine is still running after an update, stop it with `navak engine stop` or **Выход** in the tray menu, then start it again. If the window reports an unknown function, install matching versions of the window and engine. [Installation and updates](install.md)

## Waiting for Windows Credential Manager

When engine status says `waiting for … in Windows Credential Manager`, session startup is paused until Navak can load the complete set of values used for redaction. The message identifies the group concerned.

Open Credential Manager → Windows Credentials under the account running Navak. MCP records begin with `Navak/mcp/`, provider records with `Navak/provider/`, and the bot token uses `Navak/telegram-bot`. Restore access if the store is temporarily unavailable. If a known record was damaged during a transfer, restore it from your own backup. The engine retries every three seconds. `navak engine stop` can stop a waiting engine.

If you have identified a damaged record and have no backup, have its replacement value ready before removing it. Removal erases the saved copy. After startup, enter it again for the correct provider, MCP server or bot.

## Agent missing or signed out

The welcome screen can report that no agent CLI was found. New Session also distinguishes a missing executable, a configured path that disappeared and a program that cannot start.

Run `navak doctor` for Claude Code's path, version and sign-in status. Exit code 1 indicates a missing CLI or sign-in. `claude auth status` checks Claude's own account. If you installed Claude somewhere unusual, set `path` under `[claude]` in `config.toml`. Sign in to the agent in a terminal, then choose **Проверить снова**. Follow the setup prompt if Codex reports an unconfigured Windows sandbox. [Providers](providers.md)

## A session does not respond

- A session waiting for a free slot can start after another session sleeps. Defaults are three interactive and two background sessions. Use `Z` in Resources or `navak sleep <id>`.
- After a stop, choose **Продолжить** or press `Ctrl+Shift+Enter` to resume the queue. Subscription limits can hold queued work until reset. [Scheduling and limits](automation.md)
- Press `F7` or run `navak requests` to find an unanswered permission request. `Ctrl+Shift+O` shows outgoing actions awaiting approval.
- If the state is **Ошибка** (Error), the next message retries session startup. Check the engine log for the reason.
- Closing the window leaves an active turn running. Use **Остановить** or `navak interrupt` to interrupt it.

## History search is incomplete

Run `navak search --status`. The first background pass normally starts two minutes after engine startup. Enable search under `[search]` in the configuration. For an ordinary damaged index, run `navak search --rebuild`.

When status reports protected history or skipped sources, Navak retains its last verified copy to avoid exposing previously masked values. Choose the recovery that matches the data you want.

- **Restore previous search results.** Stop the engine and restore the `index` directory, `index-files.json`, `index-replay-policy-v1.json` and, if present, `index-replay-policy.required` from the same backup. Preserve the backup's state of `index-remask.pending` and `index-remask.recover` as well.
- **Index new lines only.** This discards the previous search index and offsets. Stop the engine. Beside `index`, create a regular file named `index-remask.recover` containing the single line `start-after-current-history-v1` in ASCII or UTF-8 without a BOM. Navak keeps transcripts and indexes new complete lines after first observing each file.

Restart and check `navak search --status` again.

## Configuration and logs

`navak paths` prints the actual locations. On Windows the default settings directory is `%APPDATA%\Navak`. In the absence of `config.toml`, defaults apply. Migrating an older format leaves a `.bak-v<N>` backup. A newer unsupported format or invalid TOML produces an error. Invalid `mcp.toml` leaves the engine running without MCP servers. Inspect `navak mcp status`. Repair an invalid `tool-rules.toml` manually before editing rules in the window.

| Information | Location |
| --- | --- |
| Engine log | `%LOCALAPPDATA%\Navak\logs`, daily files starting with `engine`, 14 retained |
| Log level | `[log].level` in `config.toml`, one of `error`, `warn`, `info` (default), `debug` or `trace` |
| MCP calls | `navak mcp logs` or `%LOCALAPPDATA%\Navak\mcp\calls\calls.ndjson` |
| Window connection errors | The window has no separate connection log |

MCP call logs omit arguments and results. The MCP library's message logging is disabled. Terminal screen contents are also excluded.

## Report a problem

Describe what you did, what you expected and what happened. Include the version and diagnostics relevant to the problem.

```powershell
navak --version
navak doctor
navak engine status
navak paths
navak sessions --limit 5
navak mcp status
navak mcp logs --failures -n 10
```

For a session-list issue include the session list. For an MCP issue include the status and failed calls. To see the end of the relevant daily log, use `Get-Content "$env:LOCALAPPDATA\Navak\logs\<file>.log" -Tail 100`.

Review text and screenshots before sharing. Configuration files can contain private paths and addresses. Provider keys and MCP secret values belong in Credential Manager and are unnecessary in a report. Share only the relevant excerpts of logs or transcripts. If you find an exposed key, replace it with `***` in the report and rotate it.

## Other limitations

The choice of what `Enter` does during a turn resets when the window restarts. Each live Windows session uses a hidden `conhost.exe` process. Marking a session unread again is unavailable. In a small four-pane layout a tall permission card may extend beyond the pane. You can still use the card’s keyboard actions.
