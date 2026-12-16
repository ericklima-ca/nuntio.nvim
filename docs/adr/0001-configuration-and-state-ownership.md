# ADR 0001: Application Configuration and State Ownership

## Status
Accepted

## Context
Nuntio spans three interfaces — standalone CLI (`nuntio`), standalone TUI (`nuntio tui`), and Neovim plugin (`nuntio.nvim`) — operating on version-controlled `.http` / `.rest` files. Mixing user preferences, portable team settings, operational history, and transient UI state into a single store creates merge conflicts, accidental credential leakage, and ambiguity about which layer owns which setting.

## Decision
Each concern has exactly one authoritative owner:

| Artifact | Location | Owner / Scope | Mutability |
|---|---|---|---|
| `.http` / `.rest` files (project) | User project repository | Authoritative request definitions | User/external editor and explicit, conflict-aware lossless saves from Nuntio (amended by ADR 0009) |
| `.http` / `.rest` files (personal) | `$XDG_DATA_HOME/nuntio/workspaces/<id>/` | Application-managed standalone workspaces | Explicit user create/edit/save operations via lossless source editor (ADR 0009) |
| `nuntio.toml` | Project root | Portable, shareable non-secret project settings (`[project]`, `[workspace]`, `[http].timeout`, `[environments.<name>]`) | Committed to Git |
| `config.toml` | `$XDG_CONFIG_HOME/nuntio/` | User-global preferences, history retention, privacy defaults, security policy | User / `nuntio config edit` |
| `projects.toml` | `$XDG_CONFIG_HOME/nuntio/` | Registered project aliases, stable UUIDs, canonical paths, favorite/recent flags | Managed via `nuntio project` and TUI |
| `environments.toml` | `$XDG_CONFIG_HOME/nuntio/` | Optional non-secret global variable groups (explicit opt-in per project only) | User |
| `keybindings.toml` / `themes/*.toml` | `$XDG_CONFIG_HOME/nuntio/` | TUI keybindings and custom theme tokens | User |
| `history.db` + `responses/*.bin` | `$XDG_DATA_HOME/nuntio/` | SQLite execution history, sanitized headers, opted-in payloads, favorites, saved filters | Shared application service |
| `cookies/<ws-hash>/<env-hash>.jar` | `$XDG_DATA_HOME/nuntio/cookies/` | Workspace- and environment-isolated cookie jars (ADR 0010) | Managed by transport/session UI (`0600` on Unix) |
| `session.json` | `$XDG_STATE_HOME/nuntio/` | Lightweight, non-sensitive UI restoration state (last workspace, open tabs, selection, layout) | Atomic write on TUI navigation/exit |

### Precedence & Security Policy Boundary
Application settings resolve from highest to lowest:
`CLI args > Session overrides > Registered-project prefs > Project nuntio.toml > Global config.toml > Built-in defaults`.

Untrusted `nuntio.toml` files are strictly prevented from crossing the security policy boundary:
- `[security]`, `[history]`, `[general]`, `[tui]`, `http.verify_tls`, and `http.follow_redirects` are rejected in `nuntio.toml`.
- Project configuration can never enable payload storage, weaken credential redaction, disable TLS verification, disable `confirm_production` for `prod`/`production`, or configure executable editor commands.

## Consequences
- No duplicated authoritative copies between TOML and SQLite.
- `nuntio transport --stdio` stays strictly isolated from application config/history/session files.
- Corrupted config/registry/session files fail explicitly instead of being silently overwritten.
