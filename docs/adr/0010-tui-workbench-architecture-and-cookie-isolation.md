# ADR 0010: TUI 2.0 Workbench Shell, Interaction Modes, and Cookie Isolation

## Status
Accepted (extends ADR 0004)

## Context
Nuntio's initial TUI (v1) rendered three equally styled bordered boxes (`WORKSPACE`, `REQUEST`, `RESPONSE`), embedded response metrics inside panel borders, exposed URLs as static text, and shared a single global cookie jar (`$XDG_DATA_HOME/nuntio/nuntio_cookies.jar`) across all workspaces and environments.

To evolve into a standalone terminal-native API workbench while retaining Ratatui, Crossterm, pure rendering, and existing protocol capabilities, the shell needs clearer visual hierarchy, configurable layouts, explicit editing modes, fast non-modal focus jumping, open request tabs, and strict authentication session isolation.

## Decision

### 1. Semantic Visual Language, Centralized Glyph Registry, and Component Primitives
Guiding principle: **High information density with low visual noise.**

Extend `tui::theme::Theme` with layered surface tokens (`canvas`, `sidebar`, `surface`, `elevated_surface`, `input_background`, `selection_background`) and 9 explicit semantic roles (`primary`/`foreground`, `secondary`/`secondary_foreground`, `dimmed`, `accent`, `success`, `warning`, `danger`/`error`, `structural`/`variable`, `streaming`) plus an **independent HTTP/protocol method color namespace** (`method_get`, `method_post`, `method_put`, `method_patch`, `method_delete`, `method_head`, `method_options`, `method_grpc`, `method_sse`, `method_load`), preserving full compatibility with custom TOML themes, light, terminal-native (ANSI-16), and high-contrast themes.
- Replace pervasive `Borders::ALL` boxes with surface contrast, single-cell subtle dividers (`│` / `─`), right-aligned receding metadata in the workspace tree, and focused accent indicators.
- Centralize all UI iconography in `tui::glyphs::Glyph` with semantic icon coloring and 4 configurable modes via `[tui.icons] mode = "nerd" | "unicode" | "ascii" | "none"` in `config.toml` (live-cyclable in the TUI, defaulting to portable `"unicode"`). Individual views must consume centralized glyphs rather than hardcoding symbols.
- Provide reusable UI primitives (`tui::components`) for method pills, status badges, interactive field bars, buttons, and section tab strips with counts.

### 1a. Unified Contextual Action Registry & Command Palette
Make `tui::registry::ACTION_REGISTRY` the single authoritative catalog of user-facing actions shared by the contextual command palette (`Nuntio Actions`), keyboard shortcuts (`Keymap`), mouse actions, and registry-driven contextual help (`Overlay::Help`).
- Each registered action defines a stable dot-namespaced ID (e.g. `request.send`, `request.save`, `workspace.open_personal`), title, description, fuzzy search aliases, centralized semantic `Glyph`, category, primary `ActionScope`, availability predicate, and `BindableAction` link for live keybinding resolution.
- Invoking the Command Palette captures an immutable `ActionContext` (screen, focused panel, workspace ID, environment, request ID, tab index, execution ID). Actions matching the originating scope are prioritized at the top (`CONTEXTUAL · REQUEST`, `CONTEXTUAL · RESPONSE`, `CONTEXTUAL · WORKSPACE`, etc.), and executing an action validates/preserves the originating workspace and request context so focus shifts never target the wrong item.

### 2. Workbench Shell & Adaptive Layouts
Structure the main workspace around:
1. Compact **Global Header** (brand, workspace switcher, search trigger, prominent environment badge with protected warning, transport, active execution counter).
2. Collapsible **Primary Navigation Rail** exposing only functional destinations (`Workspaces`, `Environments`, `History`, `Catalog`, `Sessions`, `Settings`).
3. Collapsible **Workspace Sidebar** (`Ctrl+H` / `Ctrl+B` for Distraction-Free mode).
4. **Open Request Tabs** strip maintaining per-tab selection, active request/response tabs, and inspected response state (persisting non-sensitive tab IDs in `session.json`).
5. **Request Composer** + **Response Workbench** supporting user-selectable **Stacked** (top/bottom) and **Side-by-Side** (left/right) orientations, **Distraction-Free** (sidebar hidden), **Focused/Zoomed** (`z`), and **Narrow** single-panel layouts (`<74` columns).
6. Compact **Contextual Status Bar** with explicit mode badge (`NORMAL` / `INSERT` / `JUMP`).

### 3. Interaction Modes & Jump Mode
Centralize event routing around three explicit modes:
- **Normal**: Navigation (`h/j/k/l`, arrows, `Tab`/`Shift-Tab`), explicit execution (`r`), panel zoom (`z`), layout toggles, overlays.
- **Insert**: Active text editing (inline URL bar, key-value edits, search bars, live `jq>`, body editor, form modals). Navigation and execution single-key shortcuts never fire in Insert mode.
- **Jump (`Ctrl+O`)**: Overlays unique, prefix-free 1–2 character labels over currently visible interactive targets derived from the same layout geometry used for mouse hit-testing. Typing a hint focuses the target (never implicitly executes requests); `Esc` cancels cleanly.

### 4. Workspace- and Environment-Isolated Cookie Jars
Replace the single global cookie jar path with isolated per-context storage:
```text
$XDG_DATA_HOME/nuntio/cookies/<sha256-16hex(workspace_id)>/<sha256-16hex(env_name)>.jar
```
- Uses fixed-length hex digests as path segments so arbitrary workspace/environment names can never cause path traversal or collisions.
- Cookies set in one workspace or environment are never sent automatically in another workspace or environment.
- Legacy `$XDG_DATA_HOME/nuntio/nuntio_cookies.jar` is never auto-copied across workspaces; if present, it remains isolated as legacy data surfaced in the Sessions/Cookie inspector for explicit review or removal.
- Cookie jar files continue to be written atomically with `0600` permissions on Unix (noting that owner-only permissions are filesystem protection, not encryption at rest).

### 5. Deferred Subsystems (Tracked Explicitly)
The following subsystems are intentionally deferred to subsequent phases rather than stubbed with placeholder screens:
- **Phase 3**: OS credential store integration (`Nuntio Vault`) and persistent environment profile CRUD.
- **Phase 5**: Saved response snapshots, bounded persistent application cache, disk storage usage manager, and additional CLI workspace/env/secret commands.
- **Phase 6**: Cross-platform benchmarks and full visual regression matrix.

## Consequences
- Preserves pure read-only rendering (`render_app(frame, &TuiApp)`) and deterministic `TestBackend` testing.
- Eliminates cross-environment cookie leakage immediately.
- Delivers a cohesive, fast, keyboard-and-mouse workbench without introducing new external dependencies or breaking existing CLI/Neovim integrations.
