# ADR 0003: Project and Request Identity

## Status
Accepted

## Context
Users frequently rename project aliases, move directories, insert blank lines in `.http` files, edit request bodies, or accidentally declare duplicate `# @name` values. Relying solely on directory names, URLs, or display indices breaks favorites, session restoration, and history association, or causes ambiguous requests to silently collide.

## Decision
1. **Project Identity**:
   - Registered projects receive an immutable UUID v4 `id` in `projects.toml` preserved across alias renames, display name changes, and path updates.
   - Canonicalized path deduplication prevents registering the same directory or symlink under multiple aliases.
   - Unregistered directories derive a deterministic `unreg:<sha256-24hex>` ID from their canonical path, keeping histories isolated without forcing registration.
2. **Request Declaration Identity (`RequestIdentity`)**:
   - Combines `project_id`, POSIX-normalized `source_rel_path`, `explicit_name`, `heading`, 1-based `occurrence`, `source_line`, `stable_id`, `semantic_fingerprint`, and `duplicate_name`.
   - `stable_id`: uses `::name::<explicit>` when explicit `# @name` is unique in the file, `::heading::<heading>` when unique, otherwise positional fallback `::pos::<occurrence>::<method>::<url_hash>`.
   - Duplicate explicit names or duplicate headings are flagged (`duplicate_name = true`) and never collapsed onto one `stable_id`.
   - `semantic_fingerprint`: SHA-256 digest over method, URL template, HTTP version, shared/block headers, body, and metadata. Detects source edits made after temporary overrides were created.
3. **Separation of Historical Association vs Strict Dependency Eligibility**:
   - Historical browsing associates executions via `request_id` (surfacing `request_fingerprint` changes when source was edited).
   - `eligible_for_dependency` is `true` strictly for completed, non-cancelled, non-errored in-session executions; cancelled, interrupted, failed, and persisted cross-session executions are ineligible.

## Consequences
- Renaming projects or inserting lines outside a named request preserves history, favorites, and session selection.
- Stale favorites and stale temporary overrides are flagged accurately instead of silently binding to the wrong request.
