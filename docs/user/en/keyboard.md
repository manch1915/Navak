# Keyboard shortcuts and command palette

Press `Ctrl+/` in Navak for the bindings in your build. A focused pane handles its own shortcuts first. On keyboards with AltGr, the right `Alt` can produce `Ctrl+Alt` while typing. Use the command palette to reach the same actions.

## Command palette and window

Open the palette with `Ctrl+K` or `Ctrl+Shift+P`. Search all commands and sessions, prefix a query with `>` for commands or `@` for sessions. `Esc` clears the query, then closes the palette and restores focus. Theme, accent and tint choices are saved.

| Key | Action |
| --- | --- |
| `F6` / `Shift+F6` | Move forward / back through the session list, feed, composer, sidebar and status bar |
| `F7` | Focus the agent's request |
| `Esc` | Leave the current view, search, rename field or popup |
| `Ctrl+,` | Settings |
| `Ctrl+Alt+B` | Toggle right sidebar |
| `Ctrl+T` | Toggle the agent's task list |
| `Ctrl+N` | New session |
| `Ctrl+\` | Open a session beside the current one, up to four panes |
| `Alt+1` … `Alt+4` | Focus a pane |
| `Ctrl+W` / `Ctrl+Shift+\` | Close a pane / leave split view |

The window skips the composer if no session is open.

| Open a tool | Shortcut |
| --- | --- |
| Session changes / Git / two-agent review | `Ctrl+Alt+D` / `Ctrl+Alt+C` / `Ctrl+Alt+V` |
| Files / terminal | `Ctrl+Alt+E` / Ctrl + backtick |
| MCP servers / resources | `Ctrl+Alt+M` / `Ctrl+Alt+U` |
| Outbox / scheduled tasks / history search | `Ctrl+Shift+O` / `Ctrl+Shift+J` / `Ctrl+Shift+F` |
| Subscription limits / tool rules / handoff | `Ctrl+Alt+L` / `Ctrl+Shift+R` / `Ctrl+Alt+T` |

## Session list

| Key | Action |
| --- | --- |
| `↑` `↓`, `Home` `End` | Previous, next, first or last session |
| `←` `→`, `Enter` | Collapse or expand group, open session |
| `Ctrl+F` | Search titles, then use arrows, `Enter` or `Esc` |
| `Ctrl+Alt+A` / `Ctrl+Alt+P` | Next session waiting for you / pin or unpin |
| `Ctrl+Shift+A` or `Shift+Backspace` | Archive or restore. `Ctrl+Z` undoes archiving |
| `Ctrl+Alt+H` / `Ctrl+Alt+G` | Archive or active list / group by project or state |
| `F2` or `Ctrl+Alt+R` | Rename. `Enter` saves, `Esc` cancels |
| `Shift+F10` or Menu | Session menu |
| `Esc` | Reorder the list now |

## Feed, composer and queue

In the feed, arrows move between rows. `PageUp` and `PageDown` move by page, `Home` and `End` jump to the ends. `Enter` or `Space` expands or collapses a card. Use `Ctrl+↑` and `Ctrl+↓` for steps, `Alt+↑` and `Alt+↓` for your messages, and `Alt+Home` for the start of the turn. `Shift+↑` or `Shift+↓` extends a selection. `Ctrl+A` selects all, `Ctrl+Shift+C` copies the block, `Esc` leaves the feed.

| In the composer | Action |
| --- | --- |
| `Enter` / `Shift+Enter` | Send / insert newline |
| `Ctrl+Enter` / `Alt+Enter` | Steer the active turn / swap default send behaviour during a turn |
| `Esc` in an empty composer | Focus the feed |
| `Ctrl+Shift+Backspace` | Remove last attachment |
| `Ctrl+Shift+G`, `Ctrl+Shift+L`, `Ctrl+Shift+E`, `Ctrl+Shift+M`, `Ctrl+Shift+S` | Choose agent, model, effort, permission mode or MCP profile |
| `↑` / `Ctrl+↑` | Recall the latest queued message / focus queue |
| `Ctrl+Shift+Enter` | Resume a paused queue |

In the queue, use arrows to select, `Alt+↑` or `Alt+↓` to reorder, `Enter` or `F2` to edit and `Delete` or `Backspace` to remove. `Ctrl+Enter` steers the active turn with the selected message. `Esc` returns to the composer.

## Changes, files and terminal

| In Changes or Git | Action |
| --- | --- |
| `↑` `↓`, `PageUp` `PageDown`, `Alt+↑` `Alt+↓` | Move by line, page or file |
| `N` / `P` | Next / previous hunk |
| `A` / `Shift+A` | Accept hunk / file |
| `X` / `Shift+X`, twice | Reject hunk / file |
| `C` / `Delete` / `Ctrl+Enter` | Comment on a line / remove comment / send comments |
| `S` / `R` / `Tab` | Working tree or index / reload / switch tab |
| `B` / `M` / `Enter` / `Ctrl+Enter` | In Git, create branch / edit commit message / switch branch / commit |

In Files, navigate with arrows, `PageUp`, `PageDown`, `Home` or `End`. `→` and `←` open and close folders. `Enter` opens a file, `F5` reloads, `Ctrl+Enter` opens the external editor, and `Alt+Shift+R` reveals the file in Explorer. `Esc` clears the search or goes back.

In Terminal, `Ctrl+Shift+T` opens a terminal and `Ctrl+Shift+W` closes it. Copy with `Ctrl+Shift+C`. Paste with `Ctrl+V`, `Ctrl+Shift+V` or `Shift+Insert`. `Ctrl+Shift+M` enters keyboard selection. `Shift+PageUp` and `Shift+PageDown` scroll. `Ctrl+Shift+PageDown` and `Ctrl+Shift+PageUp` switch terminals.

## Panels and dialogs

| View | Keys |
| --- | --- |
| Right sidebar | Arrows navigate. `Enter` or `Space` expands. `Esc` closes |
| MCP / Resources | `R` restarts, `S` stops, `L` releases an MCP server. `Z` sleeps a session, `Delete` confirms process termination, `O` changes sort order |
| Outbox | `E` edits, `Shift+E` edits JSON, `Delete` rejects, `G` opens the session, `O` shows output, `C` copies the ID. `R` retries, `Shift+R` confirms a risky send. `PageDown` loads more |
| Schedule | `N` creates, `E` edits, `T` toggles enabled, `R` runs now, `G` opens the run session. `Shift+↑` or `Shift+↓` browses runs, `PageDown` loads more, `I` opens Desktop import. `Ctrl+Enter` saves the card |
| Tool rules | `N` creates, `E` edits, `C` tests a command. In a card use `Tab`, `Alt+A`, `Alt+T`, `Alt+P`, `Alt+X`, `Alt+W` and `Ctrl+Enter` |
| Search / limits | Arrows or page keys select a hit, `Enter` opens it, `Alt+A`, `Alt+P`, `Alt+T`, `Alt+D` filter. `R` refreshes limits |
| Agent task list | Arrows select, `Enter` or `Space` opens the card |
| Settings | Arrows select, `→` or `Tab` enters settings, `←` or `Shift+Tab` returns to sections. `Enter` or `Space` applies, `Ctrl+Tab` and `Ctrl+Shift+Tab` switch sections |
| Handoff / two-agent review | `Ctrl+Enter` confirms handoff. In review, arrows select and `Delete` cancels the review. `Esc` leaves |

Bindings that depend on the focused area are listed in `docs/KEYS.md`. The Changes panel handles `X` and `Shift+X` directly. Standalone `Alt`, `Alt+Shift` and Cyrillic input with those combinations still need testing on Windows 10.
