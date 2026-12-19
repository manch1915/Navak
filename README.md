# Navak <img align="right" src="docs/images/navak.png" width="72" height="72" alt="">

English · [Русский](README.ru.md) · [Հայերեն](README.hy.md) · [Español](README.es.md)

**Navak is a lightweight desktop client for Codex CLI and Claude Code.** On Windows, your projects share a native Rust window. When a build needs the memory, close the window. The background engine keeps your sessions running until you come back.

On four Windows VMs with empty workspaces open, Navak and its engine used **32.46 MiB of private RAM**. Codex Monitor used **103.21 MiB** and OpenCodexUI **197.90 MiB** on the same machines. These are medians for the full client process trees, with no agent turn running. [Results and method](docs/benchmarks/desktop.md)

**Windows x64** · `Navak.Desktop-win-Setup.exe` · [Installation test](https://github.com/manch1915/Navak/actions/runs/50449167342/job/155663148612) · [GitHub Releases](https://github.com/manch1915/Navak/releases)

**[Other platforms](docs/user/en/unix-desktop.md)** · Ubuntu 24.04 x86-64 and macOS 15+ on Apple silicon have a native beta for read-only Codex chats.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/main-dark.png">
  <img src="docs/images/main-light.png" alt="Navak desktop window with a project sidebar and an open conversation">
</picture>

On Windows the chat interface uses GPUI. Web previews open a separate process when you use them.

[Light theme](docs/images/main-light.png) · [Dark theme](docs/images/main-dark.png) · [Linux window](docs/images/linux.png)

## Memory and startup

The Windows downloads in this comparison were **15.18 MiB** for Codex Monitor 0.7.67 (MSI), **54.91 MiB** for the Navak 0.1.1 candidate (Setup EXE) and **235.45 MiB** for OpenCodexUI 1.16.0 (portable EXE).

On the same four machines, the median time until the window responded to a Windows message was **86 ms for Navak** and **609 ms for Codex Monitor**. Ten seconds after closing the window, Navak’s engine used **11.64 MiB** of private RAM. Codex Monitor had exited.

On Ubuntu 24.04 the empty GTK window used **63.77 MiB of private memory** and appeared in **0.57 seconds**. Both figures are medians from three launches on a virtual X11 display with the Cairo renderer and no agent running. [Measurements](docs/benchmarks/linux-window.json)

An idle engine, an open chat and a running agent have different footprints. The release benchmarks measure the complete client process tree for each scenario. [Benchmark method and compared clients](docs/benchmarks/desktop.md)

## Try it on Windows

The desktop app runs on 64-bit Windows 10 and 11 and has English and Russian menus. Install at least one agent and sign in from a terminal. Navak uses that CLI to run your sessions. [Codex CLI setup](https://developers.openai.com/codex/cli/) · [Claude Code setup](https://code.claude.com/docs/en/setup)

If you use Skiff, migrate your profile before running Navak Setup or opening the new app. The migration copies your session database and settings to a separate Navak profile. [Profile migration](docs/user/en/migrate-from-skiff.md)

To build the window, engine and command-line client, install stable Rust with the MSVC toolchain, the Visual Studio C++ build tools with the Windows SDK, and Git for Windows. Run these commands in PowerShell from the root of this repository.

```powershell
cargo build --locked --bin navak --bin navak-engine --bin navak-app
.\target\debug\navak-app.exe
```

Press `Ctrl+N`, choose an agent and a project from the list, then type your first message. For a folder Navak hasn't seen yet, you can start a session from PowerShell. Replace the path with your own project.

```powershell
.\target\debug\navak.exe new --agent codex --cwd C:\Projects\demo "Which file starts the app?"
```

## Working with several sessions

- Press `Ctrl+\` to open another conversation beside the current one. You can have up to four panes. `Ctrl+Alt+A` jumps to the next session waiting for your input.
- Type a follow-up while the agent works. `Enter` normally queues it for the next turn. `Ctrl+Enter` steers the current turn after the active tool call.
- Give a task its own Git worktree when creating a session. Inspect its diff with `Ctrl+Alt+D` and open a terminal in the project to run the tests yourself.
- Open Outbox with `Ctrl+Shift+O` to inspect outgoing actions held by your rules, such as a recognized `git push`. You can approve or decline each request. [Permissions and Outbox](docs/user/en/permissions-and-outbox.md)

The engine runs separately from the window. It can put an idle session to sleep and resume it when you send a message. If several sessions need the same MCP server, the gateway can start it on demand and share it according to its configured policy. [Session guide](docs/user/en/sessions.md) · [CLI reference](docs/user/en/cli.md)

## History search

Press `Ctrl+Shift+F` to find a message from an earlier conversation. The first search can return partial results while Navak indexes your local transcripts. [Search benchmark and reproduction steps](docs/benchmarks/history-search.md)

## Project

[User guide](docs/user/en/README.md) · [Windows installation and updates](docs/user/en/install.md) · [Roadmap](ROADMAP.md) · [Apache 2.0 license](LICENSE)
