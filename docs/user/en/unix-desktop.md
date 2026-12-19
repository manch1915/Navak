# Navak Desktop on Linux and macOS

The beta opens a native chat window for your local Codex CLI. Install Codex and sign in through its CLI before sending a message. The package includes the Navak console and foreground engine.

Choose **Project…**, select a folder and send a question with Enter. Follow-ups continue the same Codex thread. **Stop** interrupts a running turn. **New chat** starts a different conversation in the same folder. Closing the window ends its active turn.

The beta requests the Codex read-only sandbox and uses its normal sign-in. It runs with the default provider and leaves Codex command rules in effect. The Windows Outbox and permission panel are outside this beta. Use Codex CLI 0.177.4 or a compatible version.

| System | Release file | Installed programs |
| --- | --- | --- |
| Ubuntu 24.04, x86-64 | `navak-desktop_<version>_amd64.deb` | GTK 4 application menu entry and three binaries in `/usr/bin`. |
| macOS 15+, Apple silicon | `Navak-Desktop-<version>-macos-arm64-adhoc.dmg` | AppKit application bundle with its console and engine inside. |

## Linux

Open a terminal in the download directory. Replace the version in this example with the release you downloaded.

```sh
sudo apt install ./navak-desktop_0.1.1_amd64.deb
```

Open **Navak Desktop** from your application menu or run `navak-desktop`. Use `navak paths` and `navak engine status` to inspect the profile and its service. Run `navak engine start`, then `navak sessions` to read the engine's session catalog. Use `navak engine stop` to stop this profile's engine.

[See the installed GTK window with a two-turn demo conversation.](https://github.com/manch1915/Navak/blob/main/docs/images/linux.png)

## macOS

The unsigned disk image contains `Navak Desktop.app` with an ad-hoc signature. Apple Developer ID and notarization are unavailable for this build. Default Gatekeeper settings may block a downloaded copy. The native package test exercises the installed files on the build machine. The DMG filename identifies this signing status. [Apple's guide to opening downloaded apps](https://support.apple.com/en-us/102445)

To install the bundle, drag it from the disk image into Applications.

The companion programs are in `/Applications/Navak Desktop.app/Contents/MacOS/`. From that directory run `./navak-engine --foreground` in a terminal and `./navak engine status` in a second terminal to see its PID and uptime. Use `./navak engine autostart on` or `./navak engine autostart off` to configure startup at the next graphical login.

## Build from source

On Ubuntu 24.04, install Rust stable, a C compiler, `pkg-config` and `libgtk-4-dev`. On macOS, use Rust stable and the Xcode Command Line Tools with the AppKit SDK. From the source tree, build the three native programs and start the window.

```sh
cargo +stable build --release --locked -p navak-desktop-ui --bin navak-desktop -p navak-cli --bin navak -p navak-engine --bin navak-engine
./target/release/navak-desktop
```

## Platform coverage

| Capability | Linux | macOS |
| --- | --- | --- |
| Native chat window | Codex, GTK 4 | Codex, AppKit |
| Unix socket diagnostics | Engine status, paths, read-only session catalog | Engine status and paths |
| Full Windows session service, queue, tool approval UI, terminal, voice, embedded preview and Windows updates | Outside the beta | Outside the beta |

The release's `SHA256SUMS` includes both packages. Compare the matching entry with the output of `sha256sum` on Linux or `shasum -a 256` on macOS.
