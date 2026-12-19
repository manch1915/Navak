# Navak user guide

Navak brings Claude Code and Codex sessions into one Windows window. The engine keeps sessions in the background. The window shows the conversation, permission requests and file changes. Install and sign in to at least one of the official command-line tools separately.

## Start your first session

1. Install `claude` or `codex` and sign in from a terminal. [Install Navak](install.md).
2. Open Navak. If it shows **Движок не подключён** (engine disconnected), run `navak engine start`. The window connects when the engine is ready.
3. Press `Ctrl+N`. Choose the agent and project folder. For a Git repository, you can work in the existing checkout or create a separate worktree.
4. Type a task at the bottom of the window and press `Enter`. The reply appears in the conversation. Press `F7` to focus a permission request.
5. Use `Ctrl+K` to find a command. Press `Ctrl+/` to see the keyboard shortcuts.

From a terminal, start with `navak paths`, `navak doctor` and `navak sessions`. Screen labels in Russian are quoted as they appear in the app.

## Find a topic

| Topic | What you can do |
| --- | --- |
| [Installation and updates](install.md) | Install, update or remove Navak and find your data |
| [Sessions and projects](sessions.md) | Manage conversations, queued messages, archives and history |
| [Permissions and Outbox](permissions-and-outbox.md) | Review requests, set tool rules and approve outgoing actions |
| [Providers](providers.md) | Choose an agent account or configure an API provider |
| [Extensions](plugins.md) | Review publishers and permissions, install a package, run or disable it |
| [Linked computers](linked-computers.md) | Pair two installations and choose which appearance settings to share |
| [Working with code](code.md) | Review changes, use Git, open a terminal or work in a separate checkout |
| [Scheduling and services](automation.md) | Schedule tasks, set budgets, manage MCP servers and check resource use |
| [Keyboard shortcuts](keyboard.md) | Navigate the window and command palette |
| [Command-line reference](cli.md) | Work with the engine from a terminal |
| [Troubleshooting](troubleshooting.md) | Diagnose problems and collect a report |
| [Provider credentials on Linux](linux-credentials.md) | Choose a credential store and back up the encrypted vault |

Some features have only been tested with synthetic agents or without an application window. The [roadmap](https://github.com/manch1915/Navak/blob/main/ROADMAP.md) lists work planned for future releases.
