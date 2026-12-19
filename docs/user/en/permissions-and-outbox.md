# Permissions, tool rules and Outbox

An agent can ask before acting. Navak also applies your tool rules and queues recognized outgoing actions for your approval in **Outbox**.

## Answer an agent request

Press `F7` to focus the request card in the session feed. When several requests are waiting, Navak shows them oldest first, with a position such as **1 of 3**. The session list marks sessions waiting for an answer. `Ctrl+Alt+A` takes you to the next one.

- **Permission.** An **Allow {tool}?** card shows the command, path or edit, its description, and the agent's reason if provided. An edit shows the text before and after the change. You can allow it, deny it, give the agent a reason for denial, or choose **Stop the turn**.
- **Question.** Choose an option with a number or the arrow keys, or enter your own answer.
- **Plan.** An **Approve the plan?** card asks for your decision.

The buttons activate a moment after the card appears so an earlier keypress cannot answer the new request. Press `Enter` to advance or answer, and `Esc` to return to the message field.

Some permission cards offer a longer-lived decision.

- **For this session** applies to matching calls until the session process ends.
- **Always** writes a Claude Code rule. The card names the destination, such as the project settings on this machine or the shared project settings.
- **Remember in Navak's rules** saves an allow or deny rule for the session or project. For a command, Navak uses the program and up to two subcommand words, such as `cargo build` or `gh pr view`. The card shows what the rule would cover.

Outgoing commands and commands Navak cannot parse require individual decisions. The card explains when remembering a choice is unavailable. For tool input over 1 MB, the window offers denial or stopping the turn.

Answering in another window or in the CLI closes the card here. If the connection drops, Navak checks the outcome after reconnecting. From the CLI, `navak requests` lists pending requests. Use `navak answer <request>` with `--allow`, `--allow-session`, `--deny` or `--cancel`. [Command-line reference](cli.md)

## Read an application window on Windows

In an interactive session using the default profile, ask the agent to read text from the window you want. Starting with IPC 1.78, `desktop_apps` lists the application name and process ID (PID) for processes with one eligible visible window.

Check the application name, PID and full path on the access card. Choose **Allow view** to give that session access to the window text. Password field values stay hidden. Reading the window title requires a separate request and a current grant. Denying the request closes the card.

## Tool rules

Press `Ctrl+Shift+R` to open the rules panel. The strictest matching action wins, in the order `deny`, `ask`, `allow`. With no match, Navak asks. Built-in rules are read-only. Your own rules can add restrictions while the built-in rules stay in force.

A rule has a target, a pattern, a scope and an optional expiry. Targets include `Bash`, an MCP tool identified as `server/tool`, and an action class such as `git_push`. The pattern matches a command, path or arguments. Scope can cover everything, an agent, a project or a session.

Press `N` to create a rule or `E` to edit one. Deletion requires a second press. In the editor, `Alt+A` changes the action, `Alt+T` the target, `Alt+P` the pattern, `Alt+X` the choice between the full command and its leading words, and `Alt+W` the scope. `Ctrl+Enter` saves.

Press `C` in the list to test a command. Navak shows the decision and its reason without running the command. The same check is available as `navak rules test --command "git push origin main"`.

Your rules are stored in `%APPDATA%\Navak\tool-rules.toml`. The file is saved as a unit, and Navak checks each rule's example when loading it. If the file is invalid, the window reports the problem and editing stays disabled until you repair the file.

Rules depend on the command and path Navak can identify. Different option spellings, short or linked paths, and a relative path without a known project directory can give a different result. A project script can also perform work outside the scope of a rule for its launcher. Check representative commands in the rule tester.

## Outbox

Open **Outbox** with `Ctrl+Shift+O`. A pending item shows what would happen, the originating session and its event history. It expires after seven days. Pending items appear above the history of sent, rejected, failed and expired items.

### Actions that go to Outbox

Navak classifies shell command text and MCP server/tool names.

| Action | Examples |
| --- | --- |
| Push to a remote repository | `git push`, including `--dry-run` |
| Pull request | `gh pr create`, `gh pr merge` |
| Publish | `npm publish`, `cargo publish`, a container image push or a release |
| Deploy or transfer remotely | `vercel`, `kubectl`, `helm`, `terraform`, `ansible`, `ssh` or a remote file copy |
| Send a message | Email, chat or an HTTP request that writes data |
| Post or comment | A public post, comment or issue |

For example, sending an email through an MCP tool is an outgoing action. Reading an email or preparing a draft is a different operation. Navak explicitly recognizes commands such as `git status`, `git commit` and `git fetch`. Commands it cannot classify reliably follow the unknown-command policy.

The agent hook runs before the agent's usual permission check. With Outbox enabled, recognized outgoing actions still require review in modes such as `auto` and `bypassPermissions`.

### Unknown commands

| Agent and mode | Who decides |
| --- | --- |
| Claude Code `default`, `acceptEdits` or `plan` | Claude Code applies its permission policy and will usually ask. |
| Claude Code `auto` | Navak requests an answer from you. |
| Claude Code `bypassPermissions`, `dontAsk` or an unrecognized mode, and Codex `full-access` | Navak applies `unknown_when_unasked`. |
| Other Codex modes | Codex applies its own permission policy. |

This is the default in `config.toml`.

```toml
[outbox]
unknown_when_unasked = "deny"
```

`deny` blocks an unknown command and tells the agent why. `ask` currently also blocks it in the modes governed by this setting. The Codex hook cannot request an interactive answer there, and the Claude Code prompt in `bypassPermissions` has not been confirmed with a live CLI. `allow` lets an unknown command run without review. Actions performed inside it may reach an external destination. The engine logs the session and mode and omits the command text.

A matching `deny` rule still blocks the command. Recognized outgoing actions still enter Outbox. Restart the engine after changing `config.toml`.

### Review, edit or retry an item

| Action | Keys |
| --- | --- |
| Next or previous item | `↓` or `↑` |
| Edit text | `E` |
| Edit the tool arguments as JSON | `Shift+E` |
| Reject | `Delete` |
| Open the originating session | `G` |
| Toggle command output | `O` |
| Copy the ID of a sent item | `C` |
| Retry a failed item | `R` |
| Retry after acknowledging possible earlier delivery | `Shift+R` |
| Show more items | `PageDown` |

**Send** takes two separate presses within a short interval. Holding the key or pressing it as the card appears does not confirm delivery. Switching cards, changing text or state, starting an edit, or moving focus away clears the first press.

Approval applies to the revision you reviewed. If another edit changes the item, Navak asks you to review it again. Failed items require a manual retry with `R`. If a command ran or delivery is uncertain, check the destination before confirming with `Shift+R`.

By default an approved command has 300 seconds to finish. Set `send_timeout_secs` under `[outbox]` to change the limit. On timeout the engine terminates the command and its children and records the failure.

From the CLI, use `navak outbox list` and `navak outbox show <id>`. `navak outbox approve <id>` previews the item. `navak outbox approve <id> --yes --revision <N>` approves the reviewed revision. Use `navak outbox reject <id>` to reject it or `navak outbox retry <id>` to inspect a failed item before retrying.

### Logs and masking

Each Outbox item keeps its event history, delivery status and result. Navak masks command output and log text. It recognizes known MCP secrets and provider keys from Windows Credential Manager, including values learned while the engine is running. The redactor covers plain text, JSON, URL encoding, base64 and hex forms. Known-value matching has a minimum of six bytes. Pattern rules cover other recognizable formats. An unfamiliar value may still be visible in the output.

An Outbox card displays a label in place of a known value. The engine stores the original command in `navak.db` in the data directory and executes that version after approval. To change a command that displays a secret label, reject it and ask the agent to submit a replacement.

Known values are also masked in search results, quick notes, the MCP gateway call log and events exceeding the 8 MiB frame limit. Replaced or removed values remain protected until engine restart. When the engine learns a new value, it queues a background masking pass over existing search entries. You can also rebuild the index with `navak search --rebuild`.

The window uses keyed fingerprints from the engine to mask known values in agent messages and tool input and output before display or copying. Until fingerprints arrive, the window relies on its pattern rules. Your own messages are shown as entered. In `config.toml`, `[redact] feed_rules` defaults to `true`. Turning it off keeps known-value masking and turns off pattern matching in the feed. The engine also uses this setting before truncating oversized events.

The `enabled` setting under `[outbox]` controls the extra review queue. With Outbox disabled, the agent's ordinary permission prompts apply.

## Limits of the protection

Outbox classifies visible requests. It cannot inspect everything a program does after launch.

- **Scripts, aliases and shell functions.** Review what the project will run before allowing its launcher. The project's verification record covers rejection of unknown calls in `bypassPermissions`. Rechecks of the other modes remain incomplete.
- **Network access inside programs.** Project programs and interpreters can make network requests. The Outbox hook provides no network sandbox for the agent process.
- **Repository configuration.** Existing Git hooks and repository settings can affect what happens when Git runs.
- **Older Codex versions.** If the hook is unavailable, read-only sessions can run without it. By default Navak refuses to start the other affected modes and explains why. The `allow_unguarded_modes` setting permits unguarded `auto` and `full-access` sessions.
- **Managed settings.** Administrator policies for Claude Code or Codex can prevent the Navak hook from loading. Navak cannot always detect this. Claude Code versions before 2.1.295 may also proceed if a hook fails to start.
- **Other hooks.** A Navak session can enable hooks from your own `~/.claude` configuration even when the project has disabled hooks. Read-only one-off operations, including two-agent review and handoff summaries, run without the Outbox hook.
- **Hook token.** Agent commands can submit an item to the queue with the hook token. Approval is a separate decision.
- **Delivery feedback and retention.** The originating agent learns that the action is pending. Check Outbox for its final result. Removing a session preserves its Outbox history, and tables without a retention period can continue to grow.
- **Live verification.** The project records tests of remote-push handling. A push to a real remote through Outbox and the Windows Codex `auto` sandbox with networking disabled still lack live verification in this guide's source.

When you need to restrict what an agent can send, use a mode that asks for permission and keep credentials with sending privileges out of the agent process.
