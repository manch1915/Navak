# Releases

The workspace version in Cargo.toml, the tag and the release notes in `docs/releases/` must agree. The Windows build includes the desktop window, engine, console, plugin host, browser helpers, ConPTY and third-party license notices.

## Build and verify

Use stable Rust for MSVC, the Visual Studio C++ tools and Windows SDK, cargo-about 0.9.3, and Velopack CLI 1.2.161. Run the following commands from the repository root.

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo build --workspace --bins --examples --locked
cargo test --workspace --locked
pwsh -NoProfile -File scripts/dist.ps1
pwsh -NoProfile -File scripts/pack.ps1 -DistDir dist/navak-0.1.1 -Version 0.1.1
```

For release acceptance, use a disposable Windows account. Run the installer smoke test there. It installs the application for that account, runs the console, starts and stops the engine, then uninstalls the application. Packed executables must match the distribution's SHA256SUMS.

## Publish

The Release workflow builds the tag on Windows, runs the installation test, creates the migration archive and uploads the files to a draft. Check the release version, binaries and checksums before publishing the draft. Re-download the published assets and compare the hashes with SHA256SUMS. [Release workflow](../.github/workflows/release.yml)

The initial download channel is GitHub Releases. The desktop updater accepts a signed manifest when a manifest URL is configured. Its trusted public keys are compiled into the application. The private signing key belongs to the release owner. [Update keys](../crates/navak-app/src/update/keys.rs)

The Ubuntu and Apple silicon jobs build and install the package for their own platform. Each opens the installed native window offscreen and completes two messages in the same conversation with a disposable Codex fixture. A second run checks that an unavailable fixture produces an error. The Mac beta's ad-hoc app signature identifies its contents. Distributing a notarized Mac application requires the owner's Developer ID credentials. [Native packages](../.github/workflows/unix-desktop.yml)

Before publishing performance numbers, inspect the Windows benchmark captures and pair only comparable window states. Preserve the sample counts, versions, artifact digests and raw measurements alongside the reported medians. [Benchmark method](benchmarks/desktop.md)
