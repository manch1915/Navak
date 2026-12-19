# Navak roadmap

Navak uses native windows to keep the desktop client light. Windows has the full session interface. The Ubuntu and Apple silicon betas focus on asking Codex about a project. [Get started](README.md) · [Platform support](docs/user/en/unix-desktop.md)

## Release and updates

Navak 0.1.1 is available for Windows x64, Ubuntu 24.04 x86-64 and Apple silicon Macs. All three packages passed a download, checksum and launch check. [Release files](https://github.com/manch1915/Navak/releases/tag/v0.1.1) · [Installer checks](https://github.com/manch1915/Navak/actions/runs/50456865341)

- Sign the Windows executables and installer with an Authenticode certificate.
- Connect the update checker to a signed public release feed and verify an upgrade from 0.1.1 with an existing profile.

## Memory and responsiveness

- Measure an active agent turn and a web preview alongside the empty-workspace results. Include the window, engine, agent and renderer processes.
- Bring `cmd /d /c type` below **60 seconds for 50 MiB** on system ConPTY. In 0.1.1 Navak took 61.003 s and the direct Windows reader took 58.175 s. The separate **System cmd type** check in CI reports both timings and flags a miss as a warning. [Terminal results](docs/benchmarks/desktop.md#terminal-output) · [CI runs](https://github.com/manch1915/Navak/actions/workflows/ci.yml)

## In development

| Area | What works in the codebase | Work ahead |
| --- | --- | --- |
| Browser | Navak can register and diagnose a native messaging host. | Verify a complete form-filling session through the MCP gateway, including site permissions and the stop control. |
| Phone access | The paired web client can list sessions, display a conversation and queue a message. | Verify approval requests and push delivery on a physical phone. |
| Plugins | Signed WebAssembly extensions can add a palette command or a settings panel. [Extension guide](docs/user/en/plugins.md) | Check installation, activation and unloading of an idle host in a packaged Windows build. |
| Linux and macOS | The GTK and AppKit betas support a project folder, a read-only Codex chat and follow-up messages. | Bring the Windows session list, streaming responses and approval interface to both platforms. Obtain Developer ID signing and notarization for the Mac application. |
