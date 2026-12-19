# Extensions

An extension can add a command to the palette or a panel to Navak’s settings. To install one, you need a signed `.navakplugin` file and the publisher’s public key.

## Install an extension

1. Get the publisher ID and minisign public key from the publisher. Add them to `plugins.toml` beside `config.toml`. On a standard Windows installation, this directory is `%APPDATA%\Navak`. In the Hello example below, enter the key in the `public_key` field.

   ```toml
   [[publishers]]
   id = "navak-example"
   public_key = "<single-line publisher public key>"
   ```

2. Run `inspect` in the directory containing the package.

   ```powershell
   navak plugins inspect .\hello.navakplugin
   ```

   Check the publisher, version and requested permissions. Each `HTTPS host` line names a host from which the extension requests permission to fetch data over HTTPS.

3. To install the reviewed version, substitute the `review` value from the inspection output into the install command.

   ```powershell
   navak plugins install .\hello.navakplugin --review "REVIEW_FROM_INSPECT"
   ```

4. A new package starts disabled. To enable it, use the **new** `review` value printed by `install`. For a different extension, replace `hello` with its ID.

   ```powershell
   navak plugins enable hello --review "REVIEW_FROM_INSTALL"
   ```

## Run or disable an extension

Open **Extension panels** in settings, select **Hello**, then **Greeting**. Extensions that provide commands appear in the `Ctrl+K` palette. Select a session before running a command that uses `read-session` or `send-to-session`. A sent message goes into that session’s queue.

To disable an extension, use the current `review` value from the list in the `disable` command.

```powershell
navak plugins list
navak plugins disable hello --review "REVIEW_FROM_LIST"
```

If Navak reports a conflict after an update, inspect the current package and review its permissions again.
