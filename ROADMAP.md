# Navak roadmap

Navak uses native windows to keep the desktop client light. Windows has the full session interface. The Ubuntu and Apple silicon betas focus on asking Codex about a project. [Get started](README.md) · [Platform support](docs/user/en/unix-desktop.md)

## Windows release

- Verify the installer and portable package on a clean Windows account. Exercise the first launch, the upgrade from a Skiff profile and the first session after the upgrade.
- Publish the Windows packages with their checksums. Connect the update checker to a signed public release feed once the first packages are available.

## Memory and responsiveness

- Measure an active agent turn and a web preview alongside the empty-workspace results. Include the window, engine, agent and renderer processes.
- Track terminal throughput separately for programs that write in blocks and for the Windows shell. The release candidate exceeded the system console's 60-second budget with the shell. [Terminal results](docs/benchmarks/desktop.md#terminal-output)

## In development

| Area | What works in the codebase | Work ahead |
| --- | --- | --- |
| Browser | Navak can register and diagnose a native messaging host. | Verify a complete form-filling session through the MCP gateway, including site permissions and the stop control. |
| Phone access | The paired web client can list sessions, display a conversation and queue a message. | Verify approval requests and push delivery on a physical phone. |
| Plugins | Signed WebAssembly extensions can add a palette command or a settings panel. [Extension guide](docs/user/en/plugins.md) | Check installation, activation and unloading of an idle host in a packaged Windows build. |
| Linux and macOS | The GTK and AppKit betas support a project folder, a read-only Codex chat and follow-up messages. | Bring the Windows session list, streaming responses and approval interface to both platforms. Obtain Developer ID signing and notarization for the Mac application. |
