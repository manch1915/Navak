# Providers

A provider supplies the models a session can use. Open **Settings → Providers** with `Ctrl+,`.

- **Agent account.** Claude Code or Codex uses the subscription you signed in to from its own CLI. Navak leaves sign-in and token storage to that CLI. The provider list shows whether the account is connected, the CLI is missing, sign-in is required, the limit has been reached (with its reset time), or an error occurred. If sign-in is required, open the agent in a terminal and sign in.
- **Custom provider.** Enter an API address and key for your gateway, proxy or compatible service.

Select **Make default** to use an account for new sessions.

## How the agent uses your key

**Claude Code.** Use a custom API in projects you trust. Programs started by project configuration, including Git hooks, can inherit the key from the process environment.

**Codex.** For an OpenAI Responses provider, the engine keeps the key in Navak and forwards requests through a local address. Codex receives a temporary token for that session. The token expires when the process stops. Each session has a separate history folder, so waking the session resumes the same conversation. If Codex reports that the Windows sandbox needs setup, complete setup for the session's own profile and try again.

## Add a provider

Choose **Settings → Providers → Add** and fill in the fields.

| Field | What to enter |
| --- | --- |
| Name | A name you will recognize, such as `Office gateway`. |
| API address | An HTTPS endpoint. HTTP is also available for a service on this computer. Use the key field for credentials. |
| Key | A new provider requires a key. Navak stores it in Windows Credential Manager. When editing a provider, leave this field empty to keep its existing key. |
| Models | A comma-separated list. The first model is the default. |
| Agent | Choose Claude Code for Anthropic Messages or Codex for OpenAI Responses. Editing the account preserves its API type. |

Select **Check** to send a one-token request. A successful check shows **Works · N ms**. A failure identifies a rejected key, an unreachable or incompatible endpoint, an unknown model, rate limiting, insufficient credit, or a provider server error. The engine log has more detail. Keys are tied to the address where you entered them. If you change the address and the check reports that the key belongs to a different address, enter the key again.

Press `Ctrl+N`, choose the agent, connected provider, model and project folder. A connected API account stays available if you sign out of the agent's subscription account. For a handoff, select the recipient account and review the summary. Confirmation creates a separate session at the selected provider and preserves the original conversation. [Sessions and projects](sessions.md)

Before removing a provider, Navak counts its sessions and scheduled tasks. Move them to another provider so they can start again. Removing the provider also removes its stored key.

## Use the CLI

```powershell
navak providers list
navak providers add --name "Office gateway" --url https://gateway.example.test --model sonnet-office --with-key
navak providers add --name "Office Codex" --compat openai-responses --url https://gateway.example.test/v1 --model office-model --with-key
navak providers key <id>
navak providers test <id>
navak providers models <id>
navak providers default <id>
navak providers rm <id> --yes
```

Replace `<id>` with the `p-…` identifier shown by `navak providers list`. Navak derives the identifier from the name. A star marks the default account. Keys are read from a hidden prompt or standard input so their values stay out of process arguments.

`navak providers default <id>` also sets the account for `navak new --worktree`. Without `--agent`, `navak new` uses the agent type of the default account. An explicit `--agent` selects the agent type for that session. With a custom API, choose a `--model` from that provider's list.

Other `add` and `edit` options include `--compat`, `--fast-model`, `--subagent-model`, `--models-url`, `--x-api-key`, `--simple-prompt`, `--no-betas`, `--insecure-http` and `--reviewer`. The `--insecure-http` exception applies to a literal private-network IP address.

## Verification status

The project records do not document a live run of the real Claude Code CLI against a third-party API endpoint configured through this screen.
