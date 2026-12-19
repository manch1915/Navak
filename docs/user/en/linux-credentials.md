# Provider credentials on Linux

In a desktop session, Navak uses the default Secret Service collection over an encrypted D-Bus session. The service can store lookup attributes in plain text, including the application name, profile ID and entry name. The provider key and its revision are stored inside the secret. Navak keeps the profile's random ID in the private file `credentials/profile.guard`. Renaming a profile directory preserves its identity. A new profile gets a new ID.

Listing entries reads their attributes. Reading a key from a locked collection reports that it is locked. Unlock it in your usual key manager. Ordinary reads, listings and collection of redaction values run without dialogs. For an explicit owner operation, a caller can use `Store::interactive_desktop` to allow a Secret Service prompt when creating or deleting an entry. Navak uses oo7's `ReadAlias` to check the existing collection. [Secret Service specification](https://specifications.freedesktop.org/secret-service/latest-single/) · [oo7 Service API](https://docs.rs/oo7/0.6.0/oo7/dbus/struct.Service.html)

## A VPS without a user D-Bus

Choose `NAVAK_CREDENTIAL_BACKEND=encrypted-file` explicitly and supply **32 random bytes** through a separate credential manager. A Secret Service connection failure leaves the selected backend in place.

With systemd, store the encrypted credential outside the Navak data directory. Adapt this example to the host and service.

```ini
[Service]
Environment=NAVAK_CREDENTIAL_BACKEND=encrypted-file
LoadCredentialEncrypted=navak-vault-key:/etc/credstore.encrypted/navak-vault-key.cred
```

Use an operating-system random generator for the 32 bytes. Pass them on standard input to `systemd-creds encrypt` with the name `navak-vault-key`. Choose settings suitable for the host and unit. Systemd supplies `CREDENTIALS_DIRECTORY` to the service. Navak reads a private file with the fixed name and checks its length. Process arguments and environment variables contain settings and paths. A different service manager can supply a separate byte stream to `Store::encrypted`. [Systemd credentials](https://systemd.io/CREDENTIALS/) · [Service settings](https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html)

## Vault and backups

Encrypted entries and their names are stored together in `credentials/vault.bin`. Before changing the vault, Navak locks the profile and verifies the existing snapshot. It writes a separate file with mode `0600`, syncs it, replaces the snapshot and syncs the directory. The first successful write is recorded in `profile.guard`. A missing snapshot after that point, an incorrect key or damaged data causes an error. A busy profile can be retried.

Each snapshot uses a fresh 256-bit salt from the OS. HKDF-SHA256 derives a one-time AES-256-GCM key from the external key, salt and profile ID. Authentication covers the format version and the whole snapshot, including an empty vault after the final entry is removed. Copying only the snapshot to another profile fails verification, even if both profiles use the same external key. Navak clears its allocated key and plaintext buffers on release. The limits are 4 MiB of serialized data, 4,096 entries and 2,560 bytes per value. [Authenticated encryption in ring](https://docs.rs/ring/latest/ring/aead/struct.LessSafeKey.html)

File-backed redaction reads decrypt one complete snapshot under lock. On Secret Service, Navak checks the entry set before and after the batch read. A locked collection, a missing or damaged provider entry, or a change to the set fails the whole request.

Back up `vault.bin` and `profile.guard` together. Keep the means of recovering the external key separately, preferably with a different key for each profile. Restoring a complete known-good backup restores that profile's identity and state. Rolling both files back to an older valid backup cannot be detected without an independent external counter. If you lose the external key, you will need to enter your provider keys again.
