# Security policy

## Reporting a vulnerability

Share technical details privately. On this repository’s **Security** tab, select
**Report a vulnerability** to send a private report when the form is available.

If the form is unavailable, ask a maintainer for a private contact. A public
request should contain only that question. Send the report through the private
channel the maintainer provides. [GitHub reporting guide](https://docs.github.com/en/code-security/how-tos/report-and-fix-vulnerabilities/report-privately)

Include the Navak version (`navak --version`), the Windows version, and the
smallest steps that reproduce the problem. Do not include real tokens, keys or
private session content in a report; describe where they appear instead.

What to expect: an acknowledgement within 7 days, a first assessment within 14
days, and a coordinated disclosure date agreed with you. Credit is given in the
release notes unless you prefer to stay anonymous.

## Supported versions

Only the latest released version receives security fixes. While Navak is
below 1.0, older 0.x releases are not patched; update instead.

## What counts as a vulnerability

Prompts go to the provider configured for the agent. On Windows, Navak applies
tool rules and holds recognized outgoing actions for approval in Outbox.
On Linux and macOS, the desktop beta requests Codex's read-only sandbox and
uses its existing CLI sign-in. The Outbox and permission panel are Windows features.
Please report issues such as the following.

- Any way to make a tool call, message, push, post or other outbound action run
  **without** the user's confirmation, or to skip the Outbox.
- Any way to approve a permission request on the user's behalf, including by
  keystrokes typed into the composer, by text inside a tool result, a web page
  or a file, or by another local process.
- Bypasses of the tool rules or the command parser that turn a denied or
  "ask" command into an allowed one.
- Exposure of secrets: tokens or keys written to files, logs, command-line
  arguments, the clipboard or crash reports instead of Windows credential
  storage; reading or storing the CLIs' own login tokens.
- The local IPC channel (engine pipe, MCP gateway pipe) accepting requests from
  other users or from unauthorized processes, or path traversal through
  requests that name files.
- Update chain flaws: installing a manifest or package whose signature does not
  verify, downgrade or replay of releases, signing-key handling.
- Plugin sandbox escapes: a plugin using a permission it was not granted.

Out of scope: the behavior of the `claude` and `codex` programs themselves
(report that to their vendors), attacks that need an already compromised
Windows account or administrator rights, the SmartScreen warning for unsigned
builds, and social engineering of the user.

## Safe harbor

Good-faith research that follows this policy, avoids other people's data and
does not degrade the service is welcome, and we will not pursue action against it.
