set windows-shell := ["powershell.exe", "-NoLogo", "-NoProfile", "-Command"]

# List the available recipes.
default:
    @just --list

# Format check, lints and offline tests: run before every commit.
check:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets --locked -- -D warnings
    cargo test --workspace --locked

# Offline tests only.
test:
    cargo test --workspace --locked

# Tests that drive the real `claude` CLI. Needs a logged-in CLI and uses the subscription.
live:
    cargo test --workspace --locked -- --ignored --test-threads=1

# License and advisory audit of dependencies.
deny:
    cargo deny --locked --all-features check
    cargo deny --locked --no-default-features --config deny.toml --manifest-path prototypes/browser/Cargo.toml check

# Generate the third-party notices from the locked workspace dependencies.
licenses output="THIRD-PARTY-LICENSES.html":
    cargo about generate --frozen --workspace --features navak-plugins/wasmtime-runtime about.hbs -o "{{output}}"

# Run the console client, e.g. `just run doctor`.
run *ARGS:
    cargo run --quiet -p navak-cli -- {{ARGS}}

# Format the workspace.
fmt:
    cargo fmt --all

# Time-to-ready of the engine and of `navak sessions` (release build, median of 7 runs).
bench:
    cargo build --release -j 3 -p navak-engine -p navak-cli --bins --examples
    cargo run --release -j 3 -p navak-engine --example bench

# Idle memory of the engine against the 40 MB budget, also after importing the real history.
budget:
    cargo build --release -j 3 -p navak-engine -p navak-cli --bins --examples
    cargo run --release -j 3 -p navak-engine --example budget

# Open the desktop window.
app:
    cargo run -p navak-app --bin navak-app

# Open the component gallery, e.g. `just gallery --theme=light --page=states`.
gallery *ARGS:
    cargo run -p navak-app --bin navak-gallery -- {{ARGS}}

# Window start: release build, then the median of 10 runs from process creation to first frame.
app-startup:
    cargo build --release -j 3 -p navak-app
    powershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File scripts/app-startup.ps1 -Runs 10

# Fetch the shipped ConPTY (conpty.dll + OpenConsole.exe, checked by SHA-256) into .local/conpty and put it
# next to the debug and release executables; the terminal tests copy it next to themselves from that cache.
conpty-local:
    powershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File scripts/conpty.ps1 target/debug target/release

# Release build of the three executables into dist/navak-<version>/ with sizes, SHA256SUMS and licences.
dist *ARGS:
    pwsh -NoLogo -NoProfile -ExecutionPolicy Bypass -File scripts/dist.ps1 {{ARGS}}

# Sign the prepared update feed with the prebuilt ED signer. Supply the release key only for this step.
sign-manifest:
    ./target/release/examples/release-key sign --key-env NAVAK_UPDATE_SIGNING_KEY --in releases/latest.json --out releases/latest.json.minisig
