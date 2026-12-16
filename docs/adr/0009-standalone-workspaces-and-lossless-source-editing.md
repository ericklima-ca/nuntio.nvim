# ADR 0009: Standalone Personal Workspaces and Lossless `.http` Source Editing

## Status
Accepted (amends ADR 0001)

## Context
ADR 0001 originally restricted Nuntio from ever writing to `.http` files, treating the standalone TUI strictly as a read-only browser and temporary override runner over pre-existing project directories. While that guaranteed zero unintended edits to Git repositories, it prevented developers from launching `nuntio tui` from an arbitrary empty directory, authoring requests interactively, saving changes back to portable `.http` files, and resuming work across restarts without leaving the application.

At the same time, naive collection serializers that rewrite an entire `.http` document from a reduced semantic model destroy user comments, unknown directives, shared blocks, whitespace, CRLF line endings, and unrelated requests.

## Decision

### 1. Three Explicit Workspace Categories
Nuntio distinguishes three workspace types while keeping `.http` files as the single authoritative request format:

| Category | Storage | Mutability | Identity |
|---|---|---|---|
| **Personal** | `$XDG_DATA_HOME/nuntio/workspaces/<slug>/` (default: `personal`) | Application-managed `.http` files and `http-client.env.json`; explicit create/save/delete via TUI | Stable `personal:<slug>` ID (default `personal:default`) |
| **Project** | User-owned repository directory or `.http` file | Read-only during browsing; modified **only** via explicit, conflict-checked save operations | Registered UUID v4 (`projects.toml`) or deterministic `unreg:<sha256-24hex>` |
| **Temporary** | Process memory (`[Scratchpad]`) | Disposable in-memory drafts; promoted to Personal or Project workspace only via explicit `Save` | Virtual scratchpad identity |

Each workspace has its own `[Scratchpad]`. Switching workspaces never discards drafts or moves them implicitly: if the workspace being left has drafts, the TUI asks whether to keep them there (default), bring them along, or move them to a new Personal workspace. Kept drafts stay in memory exactly as written for the rest of the session; the copy on disk is still sanitized.

Running `nuntio tui` with no arguments never requires registering a project first. The default `Personal` workspace is always available on the Welcome screen and via `nuntio tui --workspace personal`, and is initialized lazily under `$XDG_DATA_HOME/nuntio/workspaces/personal/` upon first open or save.

### 2. Explicit Request Lifecycle States
Every request in the workbench has a visible, unambiguous state:
- **Saved**: Effective request matches its authoritative `.http` block on disk.
- **Modified**: Local unsaved edits exist in memory (`RequestOverride` / composer draft).
- **Temporary**: Exists only in memory (scratchpad / new unsaved tab); no file on disk yet.
- **Conflict**: The authoritative `.http` file changed externally on disk while local unsaved edits were pending.
- **Missing**: The underlying `.http` file or block no longer exists on disk.

**Separation of Save and Execute**:
- Executing a `Modified` or `Temporary` request runs the draft in memory and **never** writes to disk.
- Saving a request (`Ctrl+S`) writes to disk and **never** executes an HTTP/gRPC call.

### 3. Lossless Source-Range Editing (`app::source_edit`)
Nuntio **never** reconstructs a whole `.http` file from an incomplete AST. Instead, `app::source_edit` performs surgical, line-range-bounded transformations strictly inside the target `RequestBlock`'s line span (`start_line..=end_line`):
- Preserves original line endings (`\r\n` vs `\n`), final newline presence, all unrelated request blocks, `### Shared` blocks, document `@var = ...` declarations, plain comments (`# ...`, `// ...`), unknown `# @...` directives, gRPC directives, and `# @load` directives.
- Replaces only modified components:
  - Request line (method, URL/query params, preserving any trailing `HTTP/x.y` version).
  - Explicitly modified, added, or removed request-level headers (never copying inherited `### Shared` headers into the block).
  - Explicitly edited `# @assert` directives.
  - Explicitly modified request body (preserving `< ./file` / `<@ ./file` includes unless body was explicitly edited).
- Re-parses the transformed document in memory to validate structural integrity before writing atomically via `write_atomic`.

### 4. Conflict-Aware Persistence
Before every save to an existing `.http` file:
1. Compute the current on-disk file's SHA-256 digest and compare against the expected file digest / block `semantic_fingerprint` captured when editing began.
2. If the file changed externally and no longer matches the base snapshot, abort the write and return `SaveOutcome::Conflict`, presenting explicit choices in the UI: **Reload source**, **Save as new request**, or **Cancel** (never silent last-writer-wins).
3. Reject path traversal or symlink escapes when creating collection files in managed workspaces.

### 5. Safe cURL Import
Pasting a `curl` command into the composer URL bar or New Request / Import cURL modal parses the command strictly as data (`curl_import::parse_curl_command`), never invokes a shell, surfaces unsupported flags as diagnostics, and warns when literal credentials (`Authorization`, `Cookie`, `-u`) are detected.

## Consequences
- Users can operate Nuntio end-to-end as a standalone API workbench without ever touching an external editor, while every saved request remains a clean, diff-friendly `.http` file.
- Git-native users editing `.http` files in Neovim and Nuntio TUI simultaneously are protected from silent overwrites and noisy diffs.
- `nuntio transport --stdio` remains completely isolated from workspace storage and source editing.
