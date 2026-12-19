# navak-notify

Windows toast notifications for the Navak engine: a session finished a turn, waits for an
answer, or failed. Notifications of one session replace each other (same tag and group).
On other platforms `notify` is a no-op.

`notify` blocks for a few milliseconds (about 40-130 ms on the first call in a process). From
async code call it through `tokio::task::spawn_blocking`.

## App identity

An unpackaged program needs an AppUserModelID for its toasts. `ensure_registered()` (called
by the first `notify`) writes one value per user, no administrator rights, no shortcut:

```
HKEY_CURRENT_USER\Software\Classes\AppUserModelId\Navak.Engine
    DisplayName  REG_SZ  Navak
```

To undo: `reg delete HKCU\Software\Classes\AppUserModelId\Navak.Engine /f`.

## Why the `windows` crate directly

Compared in December 2026 (clean build with `-j 3`, release size of a toy binary that
registers the id and shows a toast; empty binary: 1.1 s debug, 126 KB):

| Option | License | Last release | What it pulls | Clean build (debug / release) | Release exe | Unpackaged app |
|---|---|---|---|---|---|---|
| `windows` 0.101 (`UI_Notifications`, `Data_Xml_Dom`, no default features) + `windows-registry` 0.101 | MIT OR Apache-2.0 | 2026-11-30 | 17 crates, same `windows-*` 0.101 family as `windows-sys` already in the workspace, no proc macros | 6.0 s / 8.3 s | 142 KB | yes, with the registry key above |
| `tauri-winrt-notification` 0.8.1 | MIT OR Apache-2.0 | 2026-07-17 | 25 crates, `windows` 0.62 with proc macros: a second, older `windows-*` stack | 11.3 s / 16.7 s | 170 KB | yes, but it does not register an id: the default borrows PowerShell's AUMID |
| `winrt-toast-reborn` 0.3.8 | MIT | 2025-09-01 | `windows` 0.61, `winreg` 0.55 (pulls `windows-sys` 0.59-0.61), `url`, 3 MB crate | not built: a third `windows-*` version | — | yes (registers via `winreg`) |
| `winrt-toast` 0.1.1 | MIT | 2022-08-14 | `windows` 0.39 | not built: abandoned | — | yes |
| `win-toast-notify` 0.1.6 | MIT | 2024-08-01 | `xml` only, but runs `powershell.exe -Command` for every toast | — | — | uses PowerShell's AUMID; spawns a ~60 MB process for about a second per toast |
| Tray balloon (`Shell_NotifyIconW`) | — | — | `unsafe` Win32 calls, a hidden window and a message-loop thread kept alive | — | — | yes, but needs a tray icon, has no per-session replacement, and Windows 10 turns it into a toast anyway |

The direct projection is the smallest, newest and shares versions with the rest of the
workspace; its WinRT methods are safe, so the crate keeps `unsafe_code = "deny"`.

## Cost

Measured with `examples/notify.rs` (release, Windows 10 19045):

- working set 5.0 MB before, 13.4 MB after the first toast; private bytes 1.1 MB to 2.2 MB.
  The rest are shared pages of the system notification DLLs, which stay mapped.
- threads 4 before, 8 just after; the extra ones are the OS thread pool and exit on their
  own after about 60 s. The crate starts no thread.
- The COM multithreaded apartment stays initialised after the first toast: the `windows`
  crate caches WinRT activation factories in statics, and tearing COM down under them would
  leave dangling pointers.

## Try it

```
cargo run -p navak-notify --example notify -- "title" "body" [wait-seconds]
cargo test -p navak-notify -- --ignored   # live test, shows a real toast
```
