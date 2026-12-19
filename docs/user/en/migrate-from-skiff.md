# Moving a Skiff profile to Navak

Run the migration on the same computer under the same OS account, **before running Navak Setup or opening Navak**. Use Python 3.10 or later with SQLite 3.37 or later. Put the two release files `migrate-skiff-profile.py` and `windows_profile_credentials.py` together. Open a terminal in their directory.

## Windows

1. Finish active turns and outgoing operations. Save uncommitted work and finish Skiff-managed Git worktrees in the old installation. Close the windows and run `skiff engine stop`.
2. Keep the old installer. If Skiff starts at sign-in, uninstall Skiff through Windows Settings → Apps. Its uninstall hook removes the old registration and retains data, the startup preference and credentials. Keep both applications and any agents using their private profiles closed during the copy.
3. Run the preflight and migration.

   ```powershell
   py -3 .\migrate-skiff-profile.py
   py -3 .\migrate-skiff-profile.py --apply
   ```

4. After the successful copy, run `Navak.Desktop-win-Setup.exe`. Check your session list, settings and access to the providers you use. The new Velopack package ID installs Navak separately. Later Navak updates target that installation.

The copies go to `%APPDATA%\Navak` and `%LOCALAPPDATA%\Navak`. SQLite backup includes committed WAL transactions, the session database and the separate installation identity. Queue content, MCP profiles, attachments and settings are copied. Generic Credential Manager entries under `Skiff/` are copied to corresponding names under `Navak/`. Values travel directly between Credential Manager entries. The report prints a count.

For portable profiles, set distinct `SKIFF_HOME` and `NAVAK_HOME`. Set both `SKIFF_SECRET_PREFIX` and `NAVAK_SECRET_PREFIX` to the namespaces actually used by those profiles. If the portable profile uses the normal Windows credential store, specify `Skiff/` and `Navak/` for the migration process only and leave both unset in normal use. Custom prefixes must be disjoint and end in `/`.

## Linux and macOS

Run `python3 ./migrate-skiff-profile.py` for preflight and add `--apply` for the copy. On Linux run `skiff engine stop` and stop any old custom service. On macOS run `skiff engine autostart off`, close the app and run `launchctl bootout gui/$(id -u)/org.skiff.engine` for a loaded LaunchAgent. Use Ctrl+C for an engine started in the terminal. The current macOS build provides diagnostics and sign-in management. macOS uses `~/Library/Application Support/{Skiff,Navak}/{config,data}`. Linux uses the configured XDG config, data and state directories. The new engine creates its own runtime files.

If your Linux data directory contains `credentials`, unpack the new Linux CLI and give its absolute path.

```sh
python3 ./migrate-skiff-profile.py --apply --linux-cli /absolute/path/to/navak
```

For Secret Service run inside your graphical login with the collection unlocked. Each new record has a separate target name. For an encrypted-file vault, set `NAVAK_CREDENTIAL_BACKEND=encrypted-file` and provide the same 32-byte master key through the external private `CREDENTIALS_DIRECTORY/navak-vault-key` file. Provision the new credential name with your existing key manager. Configure the new service with that key after migration.

## Verification and rollback

- If Navak already created a profile, stop it and move its settings and data directories into a separate backup. A destination credential without a matching source record, or with a different value, stops the import. Retry an interrupted run with the same stopped source. Completed directories carry receipts. Once migration finishes, repeating it preserves subsequent Navak changes.
- The Skiff directories and credentials remain available. To return to the previous state, close and stop Navak, remove its startup registration or uninstall it, then open the original Skiff profile with the old version. Post-migration sessions, settings and credentials stay in Navak. Run one engine at a time because both installations hold copies of scheduled-task and device identities.
- Paths inside the old profile in the main catalog's project, working-directory and transcript fields are redirected to the new copies. External projects, agent-owned transcripts, message text and user-supplied commands retain their names. Review custom commands, absolute paths in custom configuration, project-local `.skiff` settings, update feed URLs, browser registrations and plugins. WebAssembly components importing `skiff:plugin` need a build targeting Navak. Mobile links and approvals bound to credential revisions may require a new pairing or approval. Before returning to the old installation, reconcile its pending deliveries and schedules with actions Navak has already completed.
- A link, junction, special file or managed Git worktree stops migration for manual review. Save external data and uncommitted work before relocating them. Check your workflows and a separate backup before clearing the original profile.
