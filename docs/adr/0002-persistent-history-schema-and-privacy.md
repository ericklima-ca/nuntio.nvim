# ADR 0002: Persistent History Schema and Privacy Defaults

## Status
Accepted

## Context
API clients regularly handle bearer tokens, cookies, API keys, PII, and multi-megabyte responses. Persisting full headers and bodies unconditionally creates an unacceptable secret-leakage risk, while storing multi-megabyte blobs inside primary SQLite metadata tables degrades query responsiveness.

## Decision
1. **Embedded SQLite (`rusqlite` with `bundled` libsqlite3)**:
   - Requires zero external database installation across Linux, macOS, and Windows.
   - Configured with `PRAGMA foreign_keys = ON`, `PRAGMA journal_mode = WAL`, `PRAGMA busy_timeout = 5000`, and `PRAGMA synchronous = NORMAL` for safe concurrent CLI/TUI access.
   - Versioned via `schema_migrations` with transactional upgrades.
2. **Metadata-Only Privacy Default**:
   - `history.store_request_body = false`, `history.store_response_body = false`, `history.store_headers = false`, and `history.redact_sensitive = true` by default.
   - URLs are always sanitized via `redact_url` before insertion.
   - When `store_headers = true`, both request and response headers are sanitized via `redact_header_value` before insertion.
   - Every execution tracks explicit capture state (`available`, `truncated`, `not_retained`, `pruned`, `unavailable`) so the UI never pretends unretained payloads exist.
3. **External Bounded Payload Storage**:
   - Opted-in payloads are written to `$XDG_DATA_HOME/nuntio/responses/<execution-id>-{req|resp}.bin` with owner-only permissions (`0600` on Unix) prior to committing the short SQLite transaction.
   - Deletion and orphan cleanup strictly validate app-generated filenames (no path separators or `..`) and verify `!symlink_metadata().is_symlink()`, guaranteeing retention never deletes symlinks or arbitrary user files.
4. **Crash Recovery & Dependency Exclusion**:
   - Startup `recover_interrupted()` marks any leftover `running` rows as `interrupted` (`process_interrupted`).
   - Persisted cross-session history records are never automatically eligible as strict chaining dependencies.

## Consequences
- Safe out-of-the-box posture for production/enterprise APIs.
- Fast paginated queries over 10,000+ records without loading full history or large blobs into memory.
- If SQLite cannot be opened (e.g. read-only filesystem), the TUI degrades cleanly into an explicitly labeled memory-only mode without crashing or silently claiming persistence succeeded.
