# Install, update or remove Navak

Navak installs for the current user on Windows 10 or 11. Administrator rights are unnecessary. First install at least one official agent, `claude` or `codex`, and sign in from a terminal. If the welcome screen says **Не найден ни один CLI агента** (no agent CLI found), install an agent and choose **Проверить снова**. Run `navak doctor` for path, version and Claude Code sign-in diagnostics.

## Install on Windows

Download `Navak.Desktop-win-Setup.exe` and `SHA256SUMS` from the same release. Compare the installer’s SHA-256 digest with the entry for its filename. [Official releases](https://github.com/manch1915/Navak/releases)

```powershell
Get-FileHash .\Navak.Desktop-win-Setup.exe
```

Run the installer. It places Navak in `%LOCALAPPDATA%\Navak.Desktop` and adds a Start menu shortcut. Open a new terminal to use `navak`.

The Windows executables are unsigned. SmartScreen may display a reputation warning. Use the release checksum above to verify your download and follow your organization’s software policy. [Microsoft’s SmartScreen guide](https://learn.microsoft.com/windows/apps/package-and-deploy/smartscreen-reputation)

A fresh installation enables engine startup at Windows sign-in unless you previously turned it off. To change it, open **Настройки → Запуск** (Settings → Startup) or run `navak engine autostart off`. Updates preserve this preference.

## Update

In the default configuration, `[update].manifest_url` in `config.toml` is empty. **Настройки → Обновления → Проверить сейчас** directs you to install the new version manually.

1. Finish any active turn and close the Navak window.
2. Choose **Выход** (Exit) in the tray menu or run `navak engine stop`. Stopping the engine interrupts active turns and puts the sessions to sleep.
3. Run the new installer over the existing installation. Settings and sessions are kept separately from the program.

## Uninstall

Wait for active work to finish, then open **Windows Settings → Apps → Navak → Uninstall**. Uninstall stops the engine immediately and removes the program, shortcut, `PATH` entry and sign-in registration. Session data, settings and credentials in Windows Credential Manager remain available for a later installation. Velopack also keeps its installer directory at `%LOCALAPPDATA%\velopack`.

## Find your files

| Contents | Default location |
| --- | --- |
| Program | `%LOCALAPPDATA%\Navak.Desktop` |
| `config.toml` and `mcp.toml` | `%APPDATA%\Navak` |
| Session database (`navak.db`), search index and caches | `%LOCALAPPDATA%\Navak` |
| Engine logs | `%LOCALAPPDATA%\Navak\logs` |

Run `navak paths` for the actual `config`, `mcp`, `data` and `logs` paths. For a disposable test profile, `NAVAK_HOME` puts those locations under one directory. Claude Code and Codex retain their own transcripts in their own directories. Each live Windows session also uses a hidden `conhost.exe` process, typically around 10 MB.
