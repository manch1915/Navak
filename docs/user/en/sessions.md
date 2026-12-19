# Projects and sessions

A session is a conversation with one agent in a project folder. The background engine owns the sessions, so you can close and reopen the window without losing them.

## Find or start a session

The left sidebar groups sessions by project or state. Switch grouping with `Ctrl+Alt+G`. **Требуют внимания** collects sessions waiting for an answer and sessions that failed. `Ctrl+Alt+A` jumps to the next one waiting. Use the arrows to select a session and `Enter` to open it. `Ctrl+F` searches titles. While you use the sidebar the order stays stable. `Esc` reorders it immediately. Expanded project groups are remembered across restarts.

Press `Ctrl+N` to create a session.

1. Choose an installed agent. An unavailable entry is dimmed and shows the reason.
2. Choose a provider and model if available. **Основной вход** uses the agent's own account. [Providers](providers.md)
3. Choose a known project folder or your home directory. For Git repositories, choose the existing checkout or a worktree on a new branch. [Working with code](code.md)

To start in a folder the window has never seen, use `navak new --cwd <folder> "first message"`. If the engine's creation response is lost, Navak checks the session list before asking you to select the folder again. On Windows, if Codex requires sandbox setup, run the command displayed by Navak in a terminal in the project folder.

The composer has selectors for agent, model, reasoning effort, permission mode and MCP profile. Their shortcuts are `Ctrl+Shift+G`, `Ctrl+Shift+L`, `Ctrl+Shift+E`, `Ctrl+Shift+M` and `Ctrl+Shift+S`. Run `navak modes claude` or `navak modes codex` to see what each mode permits. Outbox approvals continue to apply in modes that skip the agent's own prompts. [Permissions and Outbox](permissions-and-outbox.md)

## Conversation and drafts

The feed shows replies, tool calls, command output and images. `Enter` or `Space` expands a card. When long output has been shortened, a copied block includes a truncation marker. To reveal a masked value deliberately, use the palette action **Лента: показать скрытый секрет строки**.

Each session keeps its own draft. `Enter` sends it and `Shift+Enter` inserts a line break. Type `@` for a project file or `/` for the agent's commands and skills. Paste a file or image to attach it. `Ctrl+Shift+Backspace` removes the latest attachment.

## Dictate into a draft

In builds with local dictation, open **Настройки → Обновления**, select a voice model and choose **Скачать**. The optional Silero speech detector is a separate download in **Детектор речи**.

Click the microphone and wait for **Идёт запись**. Click again to insert the transcribed phrase at the caret. Review it and press `Enter` to send. `Esc` cancels recording or recognition. For Windows voice input, place the caret in the composer and press `Win+H`.

## Queue or interrupt a turn

During a turn, `Enter` normally queues a separate message for the next turn. `Ctrl+Enter` steers the current turn after its active tool call. `Alt+Enter` swaps these two behaviours for the current window run. Stopping a turn does not withdraw a steering message the agent has already accepted.

| In the queue | Keys |
| --- | --- |
| Focus queue from composer / return | `Ctrl+↑` / `Esc` |
| Return last queued message to composer | `↑` in composer |
| Select / reorder | `↑` or `↓` / `Alt+↑` or `Alt+↓` |
| Edit / remove | `Enter` or `F2` / `Delete` or `Backspace` |
| Steer with selected message | `Ctrl+Enter` |
| Resume a paused queue | `Ctrl+Shift+Enter` |

**Остановить** interrupts the turn and pauses the queue. Choose **Продолжить** or press `Ctrl+Shift+Enter` to resume. If no stop is confirmed within ten seconds, check the feed to see whether the turn finished independently. A subscription limit can also hold the queue until its reset time. [Scheduling and limits](automation.md)

## Sleep, archive or hand off

By default an idle agent process goes to sleep after ten minutes. Sending another message wakes it. `[sessions].idle_sleep_minutes` controls the delay. The defaults allow three interactive and two background sessions (`max_live` and `max_live_background`). When all slots are occupied, messages wait. An unanswered permission request can keep a process awake.

In Resources, `Z` requests sleep. `Delete` asks for confirmation before terminating the session's processes. The conversation survives. The corresponding commands are `navak sleep` and `navak kill`.

Archive or restore a session with `Ctrl+Shift+A` or `Shift+Backspace`. `Ctrl+Z` in the sidebar undoes archiving. `Ctrl+Alt+H` switches between archived and active sessions. An inactive session goes to sleep when archived. `navak rm` removes Navak's record of a session while retaining the agent's transcript on disk. Pin with `Ctrl+Alt+P`. Rename with `F2` or `Ctrl+Alt+R`. An empty title restores automatic naming.

`Ctrl+Alt+T` prepares a handoff summary for another agent. Edit it before confirming. Navak requests a second confirmation if the summary may contain a key or password. The new session works in the same directory and receives the default provider. Finish work in one session before continuing in the other.

## Search transcripts

`Ctrl+Shift+F` searches messages, tool calls and output from previous Claude Code and Codex sessions. Use words, quoted phrases or a prefix such as `build*`. Filter by agent (`Alt+A`), project (`Alt+P`), tool (`Alt+T`) or date (`Alt+D`). `Enter` opens the session. If Navak has no matching session record, it opens the most recent session in that project.

The low-priority indexer starts 120 seconds after engine startup or on the first search. Results can be partial while indexing. Set `enabled = false` under `[search]` to disable it. Use `navak search --status` to inspect the index or `navak search --rebuild` to rebuild it.

## Sessions on a server

The Windows engine provides the device listener. On the client computer, open a new terminal after installation and run `navak-app.exe --server=https://desk.example.org` with the HTTPS origin of your engine’s device listener. Use the scheme, host and optional port. The title bar shows “Engine on server” and the address.

For the first connection, issue a pairing code under **Settings → Devices** on the engine computer. Enter it in the server window, press Enter and compare the two digits on both computers. Select **Read sessions** as the only permission. On subsequent launches with the same origin, the window retrieves its device credential from Windows Credential Manager.

The list shows sessions visible to the device and their states. It refreshes every 15 seconds. Use the buttons below the list to refresh immediately or change pages. Tab moves between rows and buttons. The arrow keys move between rows, and Home and End focus the first and last rows on the page. Enter activates the focused button. To revoke access, open **Settings → Devices** on the engine computer and revoke **Navak Desktop**.
