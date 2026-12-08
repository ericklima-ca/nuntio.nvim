# ADR 0006: Environment Scope, Provenance, and Protection

## Status
Accepted

## Context
Users rely on existing `.env*` and `http-client*.env.json` files shared across JetBrains HTTP Client, VS Code REST Client, and `nuntio.nvim`. Introducing a proprietary replacement format would break compatibility, while silently injecting global variables across projects or executing against production without confirmation creates serious operational risk.

## Decision
1. **Full Format Compatibility & Provenance Tracking**:
   - Preserves exact core layering (`OS -> explicit global groups -> .env* -> http-client*.env.json -> document/shared/block @var -> temporary session overrides`) while recording the winning source and shadowed override history for every variable in `app::environments::InspectedEnv`.
2. **Explicit-Import-Only Global Groups (`environments.toml`)**:
   - Global variable groups in `~/.config/nuntio/environments.toml` are never injected automatically into projects. A project must explicitly list imported group names under `[environments.<profile>].global_groups` in `nuntio.toml`.
3. **Scoped, Non-Persisted Session Overrides**:
   - Interactive session variable overrides are scoped strictly to `(project_id, environment_name)` in memory and are never written to `.env`, JSON files, or `session.json`.
4. **Secret Masking & Temporary Reveal**:
   - Variables from private files (`.env.local`, `.env.*.local`, `.env.private`, `http-client.private.env.json`, `http-client.env.private.json`), sensitive names, or credential-like values are masked by default (`••••••••••`).
   - Explicit reveal (`v`) is temporary and resets automatically when leaving the inspector view; revealed values are never logged or saved.
5. **Protected Environment & Destructive Confirmation**:
   - Environments marked `protected = true` in `nuntio.toml`, as well as `prod` / `production` when `security.confirm_production = true`, require explicit confirmation in `ConfirmExecute` (defaulting focus to `[ Cancel ]` and ignoring unrelated keypresses).

## Consequences
- Zero migration friction for existing `.http` projects.
- High visibility into where every resolved variable originated, with strong guardrails against accidental production mutations.
