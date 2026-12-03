# Security

Shōkai holds database credentials, so this matters.

## Reporting a vulnerability

Please do not open a public issue. Use the repository's [**Security → Report a vulnerability**](https://github.com/vncsalencar/shokai/security/advisories/new) form, which opens a private advisory. This is a personal project maintained in spare time, so replies are best-effort, but security reports are read first.

## What the app does with secrets

- Saved passwords go to the platform credential store: the macOS Keychain, the Windows Credential Manager, or the Secret Service on Linux. They are never written to the connections file.
- `connections.json` holds host, port, user, database and SSL mode in plain text.
- Logs never contain SQL text, row values or passwords. Connection attempts are logged with the password redacted.
- A password in a command-line URL is visible in the process list while the app runs.
- `shokai mcp` talks only over stdin and stdout to the program that started it, and never listens on the network. What it returns (table names, query results) goes to that AI assistant and, from there, to its model provider. It is read-only unless started with `--allow-writes`, and even then refuses connections set to read-only or to confirm writes.
- The command line uses the same credential store as the app. `SHOKAI_PASSWORD` and `--password-stdin` keep passwords out of the process list.
- TLS **Prefer** and **Require** do not verify the server certificate, matching `libpq`. **Verify** checks the certificate and host name against the Mozilla root store.

## Supported versions

Only the latest release receives fixes.
