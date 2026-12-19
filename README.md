# Navak <img align="right" src="docs/images/navak.png" width="72" height="72" alt="">

English · [Русский](README.ru.md) · [Հայերեն](README.hy.md) · [Español](README.es.md)

**Navak is a lightweight desktop client for Codex CLI and Claude Code.** On Windows, your projects share a native Rust window. When a build needs the memory, close the window. The background engine keeps your sessions running until you come back.

On four Windows VMs with empty workspaces open, Navak and its engine used **32.46 MiB of private RAM**. Codex Monitor used **103.21 MiB** and OpenCodexUI **197.90 MiB** on the same machines. These are medians for the full client process trees, with no agent turn running. [Results and method](docs/benchmarks/desktop.md)

**[Download Navak 0.1.1 for Windows x64](https://github.com/manch1915/Navak/releases/download/v0.1.1/Navak.Desktop-win-Setup.exe)** · [Portable ZIP](https://github.com/manch1915/Navak/releases/download/v0.1.1/Navak.Desktop-win-Portable.zip) · [Release notes](https://github.com/manch1915/Navak/releases/tag/v0.1.1) · [Checksums](https://github.com/manch1915/Navak/releases/download/v0.1.1/SHA256SUMS)

[Ubuntu 24.04 x86-64 · DEB](https://github.com/manch1915/Navak/releases/download/v0.1.1/navak-desktop_0.1.1_amd64.deb) · [macOS 15+ Apple Silicon · DMG](https://github.com/manch1915/Navak/releases/download/v0.1.1/Navak-Desktop-0.1.1-macos-arm64-adhoc.dmg)

The native Linux and macOS betas support read-only Codex chats. [Installation guide](docs/user/en/unix-desktop.md)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/main-dark.png">
  <img src="docs/images/main-light.png" alt="Navak desktop window with a project sidebar and an open conversation">
</picture>

Navak 0.1.1 on Windows, showing the Harbor sample project. The native GPUI window displays a saved conversation alongside the files that changed. Web previews start a separate process when you open them.

[Light theme](docs/images/main-light.png) · [Dark theme](docs/images/main-dark.png) · [Linux window](docs/images/linux.png)

## Memory and startup

The Windows downloads in this comparison were **15.18 MiB** for Codex Monitor 0.7.67 (MSI), **54.91 MiB** for Navak 0.1.1 (Setup EXE) and **235.45 MiB** for OpenCodexUI 1.16.0 (portable EXE).

On the same four machines, the median time until the window responded to a Windows message was **86 ms for Navak** and **609 ms for Codex Monitor**. Ten seconds after closing the window, Navak’s engine used **11.64 MiB** of private RAM. Codex Monitor had exited.

On Ubuntu 24.04 the empty GTK window used **63.77 MiB of private memory** and appeared in **0.57 seconds**. Both figures are medians from three launches on a virtual X11 display with the Cairo renderer and no agent running. [Measurements](docs/benchmarks/linux-window.json)

An idle engine, an open chat and a running agent have different footprints. The release benchmarks measure the complete client process tree for each scenario. [Benchmark method and compared clients](docs/benchmarks/desktop.md)

## Try it on Windows

The desktop app runs on 64-bit Windows 10 and 11 and has English and Russian menus. Install at least one agent and sign in from a terminal. Navak uses that CLI to run your sessions. [Codex CLI setup](https://developers.openai.com/codex/cli/) · [Claude Code setup](https://code.claude.com/docs/en/setup)

If you use Skiff, migrate your profile before running Navak Setup or opening the new app. The migration copies your session database and settings to a separate Navak profile. [Profile migration](docs/user/en/migrate-from-skiff.md)

Run `Navak.Desktop-win-Setup.exe` and open Navak from the Start menu. Windows may show a SmartScreen prompt because this release is unsigned. To check the download, compare its SHA-256 with the published checksums.

Press `Ctrl+N`, choose an agent and a project from the list, then type your first message. If your project is missing from the list, open a new PowerShell window and start a session in that folder. Replace the example path with your own.

```powershell
navak new --agent codex --cwd C:\Projects\demo "Which file starts the app?"
```

<details>
<summary>Build from source on Windows</summary>

To build the window, engine and command-line client, install stable Rust with the MSVC toolchain, the Visual Studio C++ build tools with the Windows SDK, and Git for Windows. Run these commands in PowerShell from the root of this repository.

```powershell
cargo build --locked --bin navak --bin navak-engine --bin navak-app
.\target\debug\navak-app.exe
```

</details>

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
