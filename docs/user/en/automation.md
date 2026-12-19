# Schedules, limits, MCP and resources

## Schedule a task

`Ctrl+Shift+J` opens tasks and their run history. A task starts a new agent session with a saved prompt. Leave the engine running for scheduled execution.

| Field | Meaning |
| --- | --- |
| Name and prompt | What the task is called and what its session receives |
| Schedule and time zone | The five cron fields are minute, hour, day of month, month and day of week. `0 9 * * 1-5` runs at 09:00 on weekdays in the chosen IANA zone |
| Project folder | Agent working directory. A folder is required to enable the task |
| Agent, model and permission mode | Choose `claude` or `codex`. An unspecified mode uses the agent's normal permission prompts |
| Budget | Maximum minutes and turns per run |
| Enabled and catch-up window | Disabled tasks run manually. A missed slot within `--catch-up-days` can be caught up once. The default is seven days |

Press `N` to create a task, `E` to edit and `Ctrl+Enter` to save. `Esc` leaves the card without saving. `T` toggles scheduling and `R` runs a task immediately, including a disabled one. Use `Shift+↑` or `Shift+↓` to select a run, `G` to open its session and `PageDown` for earlier runs. `Delete` asks for a second press before removing the task and its history. Let an active run finish first.

```powershell
navak schedule add --name "Morning test report" --cron "0 9 * * 1-5" --zone UTC --cwd C:\Projects\example --prompt "Summarize the test results" --agent codex --max-minutes 20 --off
navak schedule list
navak schedule enable 1
navak schedule run 1
navak schedule runs --limit 5
```

`add` requires `--name`, `--cron`, `--zone`, `--cwd` and `--prompt`. Use `--prompt -` to read from standard input. Replace `1` with the task ID returned by your installation. Under `[schedule]` in `config.toml`, `enabled = false` switches all tasks to manual execution.

**Import from Claude Desktop.** Press `I` to preview the tasks found on this computer. Select folders with `Space` or toggle all with `A`, then confirm with `Ctrl+Enter`. In the CLI, `navak schedule import` previews the import. On IPC 1.74 or newer, `navak schedule import "<task folder name>" --json` previews a specific folder. Imported tasks start disabled. Check the working directory, time zone and cron. If Desktop records disagree about the same task folder, set its working directory and schedule before enabling it with `T`.

## Subscription limits

`Ctrl+Alt+L` shows usage for each agent's five-hour and weekly windows, the reset time and the age of the readings. `R` refreshes the display. Use `navak limits --json` from the CLI. The agents supply the readings during turns. Before the first turn there may be no data.

At 80% usage Navak warns. At 95% it can hold that agent's queued messages until the limit resets or fresh data shows capacity. An active turn continues. Configure `warn_percent`, `pause_percent` and `pause_queue` under `[limits]`. Set `pause_queue = false` to display limits without holding messages.

## Shared MCP servers

`Ctrl+Alt+M` opens the MCP panel. The gateway on `127.0.0.1` shares one server across sessions. Define servers and profiles in `mcp.toml` next to `config.toml`, normally in `%APPDATA%\Navak`. If parsing fails, the engine starts with an empty gateway and `navak mcp status` reports the error.

```toml
[[servers]]
name = "docs"
policy = "parallel"
[servers.transport]
type = "http"
url = "https://docs.example.test/mcp"
secret_headers = ["Authorization"]

[[profiles]]
name = "reference"
servers = ["docs"]
```

| Policy | Sharing behaviour |
| --- | --- |
| `parallel` | Concurrent requests. This is the default |
| `serial` | One request at a time. Defaults allow up to 32 queued requests and a ten-minute wait |
| `exclusive` | One session holds the server until release. Default idle lease is 120 seconds |

The default idle-stop time is 600 seconds, call timeout 300 seconds and start timeout 180 seconds. `idle_stop_seconds`, `call_timeout_seconds` and `start_timeout_seconds` change them. Put just the names of secret headers or environment variables in `secret_headers` and `secret_env`. Use `navak mcp secret set <server> <name>` to enter the value privately or on standard input. Command arguments and URLs may be visible to other processes.

A profile selects the servers available to a session. `[mcp].default_profile` defaults to `all`. Choose a different profile with `Ctrl+Shift+S`. It takes effect when the session process next starts. In the MCP panel, `R` restarts a server, `S` stops it and `L` releases its lease. `Enter` expands recent calls. The call log omits arguments and results.

Use `navak mcp status`, `navak mcp logs` and `navak mcp profiles` to inspect the gateway. `navak mcp reload` rereads the configuration and stops changed servers, interrupting their in-flight requests. Preview a Claude configuration import with `navak mcp import-claude --dry-run`. Imported secret values go to Credential Manager.

The gateway supports HTTP and stdio servers. SSE servers are skipped on import. MCP logging-level changes, resource subscriptions, sampling, elicitation and roots are outside the forwarding interface. The panel counts servers from Codex's own configuration separately. Processes running as the same Windows user may read a live session's connection file and its token.

### Connect Linear or Slack

In the palette (`Ctrl+K`), choose **Открыть подключения MCP**. For Linear, choose **Sign in to Linear**, approve read access in your browser and return to Navak. A successful connection shows **Connected · Read access**. The panel lets you reopen the sign-in page, cancel a pending login or resume a saved account.

In builds with registered Slack app support, choose **Set up Slack app**. Register `http://127.0.0.1` as the app's redirect URL. Enter the client ID and client secret in the panel, choose **Save application**, then **Sign in to Slack**. The displayed scope is **Search public channels**. The registered-app flow has been tested with a local issuer. A real workspace still requires the owner's registration and consent.

## Private Telegram chat

In Settings → Telegram, save your bot token and request a pairing code. Open the link in your private chat. Compare the name and account ID shown in Navak, then choose **Привязать** (Pair). You can revoke access from the same screen.

Use `/sessions` and select a session before sending a message. A question notification may include response options. **Разрешить один раз** grants a single request with fully visible arguments. Review complex requests on the computer. **Отложить** removes the chat buttons and leaves the Outbox card in Navak.

A reply addressed to your paired private chat has an **Отправить** (Send) button. Confirm to receive it once. Reply to that Telegram message to return to the same session. Confirm messages to other people in the Navak window.

### Confirm a push to your own branch

For a personal GitHub repository, sign in with the system-wide GitHub CLI and name an existing working branch in `telegram-branches.toml` in the Navak settings directory.

```toml
[[branch]]
repository = "owner/project"
name = "work/ui"
```

Check the repository, branch and full commit hash before selecting **Отправить**. The button applies to a normal HTTPS push to one permitted branch. Navak verifies ownership, protection rules and the remote commit. Default and protected branches require a desktop decision. If the branch changed, review the refreshed Outbox request. Remove a branch from the file to withdraw permission.

### Transcribe a voice message

Voice recordings stay in Telegram by default. To enable transcription, add an OpenAI-compatible provider. In Settings → Telegram → **Голосовые**, select the provider and speech model. Check the destination URL before enabling it. Transcription sends the audio to that provider and consumes its API quota.

Wait for the bot's confirmation in your private chat, choose a session and record a new message. Recordings are eligible from the second after the bot's message. **Править** lets you edit and review the transcript. **Отправить** sends the displayed text to the selected session. Reconfirm the destination after changing its URL or key. If Telegram fails to confirm the change, transcription is disabled. Unpairing revokes consent.

## Resources

`Ctrl+Alt+U` shows engine memory against its budget and groups processes by session. `O` changes sorting. `Z` requests sleep. `Delete` asks to terminate that session's processes immediately. An active turn and open permission prompt end, and the conversation is retained. Select the confirmation with `Tab` or arrows, confirm with `Enter` or cancel with `Esc`. The CLI equivalent for inspection is `navak ps`.
