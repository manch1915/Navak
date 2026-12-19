# Working with code

Changes, Git, Files, MCP servers and Resources all refer to the open session's folder. Press `Ctrl+Alt+B` to show or hide the right panel.

## Preview a project

In a build with project preview, open the project session, press `Ctrl+K` and search for *browser*. The panel lists the servers from the project configuration. On first use, select **Review**, inspect the launch command in Outbox, and approve it. Return to the server, select **Start**, then use the globe button to open the page.

To visit another page on the same server, select the address, enter a path such as `/settings`, and press `Enter`. Use the arrows for navigation history and the circular arrow to reload. The phone and tablet buttons set the page width to 375 and 768 CSS pixels. **Fit page to panel** restores the normal width. Hover over a button for its name.

The plus beside the address opens another tab for the same project. You can keep up to six tabs open. Select a tab by name to return to its page, history and form entries. Use the close button to close the selected tab. Opening the command palette temporarily hides the page. `Esc` restores the same tab and any unfinished address edit.

To refer to an element in your message, select the pointer button in the browser panel and click the element. With the panel focused, `Ctrl+Shift+S` also starts selection. The draft gains a chip with a short markup preview. Its tooltip includes the available CSS properties. You can attach up to eight elements. `Backspace` removes a chip and `Esc` cancels an unfinished selection.

When you send the message, Navak includes the element’s structural path in the message text. The attachment contains up to 4 KiB of masked markup, with a marker at the end if it was shortened. The agent can read the last attachment you sent. If the masking rules change or the engine restarts, the structural path identifies the element.

## Pair the Chrome or Edge extension

In development builds using IPC 1.81 or later, open **Settings → Devices → Browser pairing**. The code appears automatically when the extension first connects. If the browser shows **Not paired**, choose **Request a code**.

Compare all eight digits in Navak and the extension popup, including leading zeros. If they match, choose **Pair browser** in the extension, then **Codes match · Pair** in Navak. If the code changes, compare the new offer again. **Decline** cancels the current offer. **Unpair** disconnects a paired browser.

## Session artifacts

Press `Ctrl+K`, choose **Artifacts**, select a document and press `Enter`. HTML and Markdown open for reading. Page through long documents with `PgUp` and `PgDn`. Press `I` to switch a document or diagram between its rendered view and source.

The arrows beside the version number select earlier and later versions. Press `Space` to compare the selected version with the previous one. The download button opens a dialog to save the source. Diagrams can also be saved as SVG or PNG.

## Review changes

Press `Ctrl+Alt+D` to see the session diff, organized by changed file and hunk. The panel tells you when the session folder is outside a Git repository.

| Action | Keys |
| --- | --- |
| Move up or down a line | `↑` or `↓` |
| Next or previous file | `Alt+↓` or `Alt+↑` |
| Next or previous hunk | `N` or `P` |
| Stage the hunk | `A` |
| Stage the whole file | `Shift+A` |
| Discard the hunk | `X` twice |
| Discard the whole file | `Shift+X` twice |
| Switch between the index and the working tree | `S` |
| Refresh | `R` |
| Comment on a line | `C` |
| Delete a comment | `Delete` |
| Send comments to the agent | `Ctrl+Enter` |
| Switch between Changes and Git | `Tab` |

**Accept** stages the selected changes in the Git index. **Reject** discards them from the file on disk and requires a second press. Renamed files and binary files can only be staged or discarded as a whole. If a file changes after you view the diff, Navak refreshes it and asks you to review the current changes. While the agent is editing, wait for the turn to finish. The panel indicates when it can show only part of a large diff.

### Line comments

Press `C` on a line, type the comment, and press `Enter` to keep it or `Esc` to cancel. `Ctrl+Enter` sends all pending comments in one message with the quoted diff lines. A message can contain up to 100 comments, each up to 8 KB. If the engine's acknowledgment does not arrive, the comments stay in the panel because the message may already have been delivered.

### Branches and commits

`Ctrl+Alt+C` opens Git. The panel shows the current branch, its ahead and behind counts (`↑N ↓M`), the branch list and the commit message.

| Action | Keys |
| --- | --- |
| Move through the branch list | `↑` or `↓` |
| Switch to the selected branch | `Enter` |
| Create a branch | `B`, type the name, `Enter` |
| Edit the commit message | `M` |
| Commit staged changes | `Ctrl+Enter` |

Stage at least one change before committing. If local changes prevent a branch switch, the panel shows Git's explanation. The Git panel shows the current branch immediately. The feed header reads from the worktree list and may show the old branch name until restart.

In the Git tab, `V` shows the pull request, `P` prepares a pull request and `U` prepares a push. Creating a pull request or pushing requires your approval in Outbox. The `navak git` CLI commands are local. [Permissions and Outbox](permissions-and-outbox.md)

## Review a diff with two agents

Press `Ctrl+Alt+V` for **Check with two agents**. One agent looks for problems in the diff and the other checks each finding. Both reviewers have read-only access. File edits, shell commands and network access are disabled for the review.

1. Review the estimate for the number of files, characters, turns and tokens.
2. Press `Enter` twice to start. The review consumes both agents' subscription allowances.
3. The panel shows the current agent and round. A review can run for up to three rounds. Press `Delete` to cancel.
4. Read each finding, verdict and supporting evidence. The report marks an `INVALID` verdict without evidence and counts findings that were confirmed or still need your judgment.

Both `claude` and `codex` must be installed. The diff must contain changes and be at most 256 KB. Request a new estimate if the diff has changed. Earlier reviews remain in the list.

From the CLI, `navak review <session>` estimates the review and `navak review <session> --yes` starts it. Use `--target unstaged|staged|base` to choose the diff, `--first claude|codex` to choose the first reviewer, and `--timeout` to set the time limit.

## Files

`Ctrl+Alt+E` opens the session's file tree and preview. The tree recognizes `.gitignore` and marks ignored entries, changed files, additions and untracked files. Each folder shows up to 100,000 entries.

| Action | Keys |
| --- | --- |
| Move up or down | `↑` or `↓` |
| Expand or collapse a folder | `→` or `←` |
| Open a file | `Enter` |
| Search the visible entries | Type part of a name |
| Refresh | `F5` |
| Open in an external editor | `Ctrl+Enter` |
| Show in File Explorer | `Alt+Shift+R` |
| Return to the tree or close the panel | `Esc` |

The preview offers an external editor for binary or oversized files. It leaves links unexpanded. For programs and scripts, use **Show in File Explorer**. Navak does not execute them from this view.

## Terminal

``Ctrl+` `` toggles the session terminal and `Ctrl+Shift+T` opens another one. The shell starts in the session folder, using Windows PowerShell when available and `cmd` otherwise. Hiding the terminal keeps it running.

| Action | Keys |
| --- | --- |
| Open a terminal | `Ctrl+Shift+T` |
| Close the terminal and end its programs | `Ctrl+Shift+W` |
| Copy | `Ctrl+Shift+C`, or `Ctrl+C` when text is selected |
| Paste | `Ctrl+V`, `Ctrl+Shift+V` or `Shift+Insert` |
| Select using the keyboard | `Ctrl+Shift+M`, then the arrow keys. `Enter` copies and `Esc` exits selection. |
| Scroll | `Shift+PageUp`, `Shift+PageDown`, `Ctrl+Shift+Home` or `Ctrl+Shift+End` |
| Next or previous terminal | `Ctrl+Shift+PageDown` or `Ctrl+Shift+PageUp` |
| Move focus out of the terminal | `F6` |

While the terminal has focus, most keys go to the shell. The command palette (`Ctrl+K` or `Ctrl+Shift+P`), `F6`, `Shift+F6` and ``Ctrl+` `` remain available to the window.

Pasting multiple lines or opening an address asks for confirmation. Press `Enter` to continue or `Esc` to cancel. The paste limit is 1 MB. Defaults under `[terminal]` in `config.toml` are four terminals per session, 16 overall and 2,000 scrollback lines. A finished terminal with no viewers remains available for 30 minutes.

Killing or removing the session, or removing its worktree, ends its terminals. Terminal screen contents stay out of the logs.

## Use a worktree for a task

A worktree gives the agent a separate checkout of the repository on its own branch. When choosing a repository for a new session (`Ctrl+N`), select the separate worktree option. Navak names the branch `navak/<id>-<slug>`, with the slug derived from the title. Use the CLI to choose your own slug, copy files, or link directories into the worktree.

```powershell
navak new --cwd C:\Projects\demo-shop --worktree --copy .env --link node_modules "Add an orders page"
navak worktree list
navak worktree create C:\Projects\demo-shop --slug orders --base main
```

Use **Remove the worktree** in the right panel to review what would be lost. Navak keeps the branch if it contains commits that exist nowhere else. **Delete with the files** requires a second press and permanently deletes the files. Sessions using the worktree stop before removal. If a file is busy, the engine finishes cleanup at its next start.

`navak worktree remove <folder> --dry-run` reports unsaved work. `--force` also removes worktrees with modified or untracked files and discards those changes.
