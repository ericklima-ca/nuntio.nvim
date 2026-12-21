<p align="center">
  <img src="assets/logo.png" alt="nuntio.nvim logo" width="180" />
</p>

<h1 align="center">Nuntio</h1>

<p align="center">
  A local-first, file-first, keyboard-first API development environment for <code>.http</code> and <code>.rest</code> files — featuring a native <strong>Neovim plugin</strong> (<code>nuntio.nvim</code>), plus a standalone <strong>Terminal UI (TUI)</strong> and scriptable <strong>CLI</strong> <em>(Beta — in development)</em>.
</p>

<p align="center">
  <a href="https://github.com/ericklima-ca/nuntio.nvim/actions"><img src="https://github.com/ericklima-ca/nuntio.nvim/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://opensource.org/licenses/MIT"><img src="https://img.shields.io/badge/License-MIT-blue.svg" alt="License: MIT" /></a>
  <a href="https://neovim.io"><img src="https://img.shields.io/badge/Neovim-%E2%89%A5%200.10-green.svg" alt="Neovim >= 0.10" /></a>
</p>

> **The HTTP file is the project. Nuntio is the application through which you interact with it.**
> No proprietary collections, mandatory cloud accounts, or background daemons.

---

## Three Complementary Interfaces

- **Nuntio TUI (`nuntio tui`)** *(Beta — in development)*: Standalone Ratatui terminal application with registered projects, gitignore-aware workspace discovery, environment provenance inspection, temporary request overrides, in-TUI syntax-highlighted body editor, file picker, live `jq` filtering with key completion, JSON tree & table views, response diffs, live SSE event viewer, cookie jar inspector, embedded load benchmarking, OpenAPI explorer, and SQLite execution history.
- **Nuntio CLI (`nuntio run` / `list` / `load` / `openapi` / `project` / `config` / `history` / `capabilities`)** *(Beta — in development)*: Fast, reproducible terminal execution for scripting and CI with native Reqwest/Tokio HTTP/1.1 & HTTP/2, first-class unary and server-streaming gRPC via Tonic + server reflection or local `.proto`/protoset schemas, live SSE JSONL streaming, and `--transport curl` compatibility.
- **Neovim Plugin (`nuntio.nvim`)**: Pure Lua editor-native experience powered by `curl` (default) or optional `transport = "native"`, with in-process LSP, `# @assert`, request chaining, OpenAPI integration, and `:Nuntio load`.

---

## Features

- **Standard `.http` / `.rest` Syntax**: Compatible with JetBrains HTTP Client, VS Code REST Client, and Kulala files.
- **Pure Lua & cURL**: Requires only standard `curl` and Neovim $\ge$ 0.10. No background daemons, proprietary binaries, or external dependencies.
- **Native, Keyboard-First UI**:
  - **Execution Separated from Visualization**: Close, reopen, toggle, focus, inspect history, or retrieve the latest response for any request without re-executing HTTP calls.
  - **Responsive Response Window**: Width-aware winbar (wide, compact, and narrow layouts) that never clips the active tab, paired with a restrained request identity header and pure line-1 payloads.
  - **Native Vim Navigation Preserved**: Standard motions (`h/j/k/l`, `w/b/e`, `{`/`}`, `v`/`V`, `y`, `/`, `f`/`F`, folds, `gx`) work naturally inside response buffers. Press `?` for live contextual help.
  - **Colorscheme & Terminal Native**: Semantic highlight links (`default = true`) adapt automatically to dark, light, and transparent colorschemes. Nerd Fonts are completely optional (`ui.icons = false`).
- **In-Process Language Server (LSP)**: Pure Lua `vim.lsp.start` client with zero binary dependencies:
  - Autocompletion (methods, RFC headers, MIME types, dynamic `$vars`, active environment variables, directives, and chained response fields).
  - **Response-aware completion**: `# @assert` subjects, JSONPath properties with types and value previews, response headers, type-appropriate operators, and observed values; `{{name.response.body.$.…}}` and `{{name.response.headers.…}}` navigate the referenced request's actual latest response. Responses are matched by strict semantic request identity only, never by a historical guess, and sensitive values are masked.
  - **Header & query intelligence**: common header values (`Cache-Control`, `Accept-Encoding`, `Prefer`, …), custom headers and values discovered in the workspace's open `.http` buffers, and query parameter names/values from documents and sent requests. Values are scoped to the same workspace and resolved API origin, list headers complete one member at a time, and only fully templated credentials (`Bearer {{token}}`) are ever suggested.
  - **Request snippets**: `req:bearer`, `req:json`, `req:paginated`, `req:login`, `req:upload`, `req:form`, `req:grpc`, `req:chat-completions`, `req:responses`.
  - Hover tooltips (live variable values, source environment files, and RFC header docs).
  - Real-time diagnostics (duplicate request names, undefined or ambiguous request references, repeated singleton headers, JSON bodies without `Content-Type`, missing body files, undefined variables, empty URLs, malformed assertions, and load directives), with quick fixes to add `Content-Type: application/json` or remove a duplicate header.
  - Document symbols, request-name definitions/rename actions, and LSP document formatting (`gq` / `:Nuntio format`).
- **Response Assertions (`# @assert`)**: Declarative API checks on status, headers, JSONPath body fields, and latency. HTTP status classes and assertion outcomes are visually distinct.
- **Server-Sent Events (SSE)**: Watch `text/event-stream` responses arrive in the response pane and keep the captured events when you cancel.
- **Load Testing (`:Nuntio load`)**: Concurrent request execution, CSV/JSON data feeders (`# @data`), per-iteration variables (`{{$iteration}}`, `{{$vu}}`), and multi-step virtual-user scenarios (`# @scenario`, `# @load-mix`).
- **Live Response Filter (`gF` / `:Nuntio filter`)**: Filter JSON responses interactively with JQ or JSONPath, with response-aware path completion and value previews. Filters are scoped per response and never leak across history entries.
- **Multi-Scope Fuzzy Request Picker (`:Nuntio find`)**: Search requests across the current buffer or workspace (`**/*.http`) via Telescope, Snacks.picker, FZF-Lua, `vim.ui.select`, or the built-in dual-pane floating picker.
- **Request Chaining & Multi-Tier Environments**: Automatic prerequisite resolution (`{{auth.response.body.$.token}}`, `# @env-json-key`) and directory-hierarchy merging of `http-client.env.json`, `http-client.private.env.json`, `.env*`, and OS variables.
- **cURL Interoperability**: Bidirectional `:Nuntio curl` and `:Nuntio from_curl`.
- **Unary & Server-Streaming gRPC Support (Beta)**: First-class `GRPC` requests inside `.http` / `.rest` files using HTTP/2 (plaintext and TLS), live incremental server-streaming (NDJSON output, live Neovim response updates, mid-stream cancellation), dynamic protobuf canonical JSON mapping via server reflection (`v1` with `v1alpha` fallback) or local `# @proto` / `# @proto-import` / `# @protoset` schemas (compiled in pure Rust via `protox`), metadata and `-bin` binary metadata, separate initial metadata and trailers, gRPC status and JSONPath assertions, cross-protocol HTTP↔gRPC chaining, CLI output/history integration, and Neovim `transport = "native"` execution — without `grpcurl` or `protoc`.
- **Standalone TUI, CLI & Native Transport (`cli/`)** *(Beta — in development)*: Cross-platform Rust binary (Linux, macOS, Windows; prebuilt release archives on `v*` tags or build from source) offering `nuntio tui` (interactive API client), `nuntio run` / `list` / `load` / `openapi` / `project` / `config` / `history` / `capabilities`, embedded SQLite history with privacy-first defaults, and `nuntio transport --stdio` for Neovim's optional `transport = "native"` backend.

---

## Installation

The interactive installer verifies SHA-256 checksums and lets you choose **Standalone app only**, **Neovim / LazyVim only**, or **Both** (pre-wired with `transport = "native"`):

```bash
# macOS / Linux (optional flags: --standalone | --lazyvim | --both)
curl -fsSL https://raw.githubusercontent.com/ericklima-ca/nuntio.nvim/main/install.sh | bash
```

```powershell
# Windows PowerShell (optional: -Mode standalone | lazyvim | both)
irm https://raw.githubusercontent.com/ericklima-ca/nuntio.nvim/main/install.ps1 | iex
```

For Neovim syntax highlighting, run `:TSInstall http` after `:Lazy sync`.

<details>
<summary>Manual Neovim setup (lazy.nvim / LazyVim)</summary>

```lua
{
  "ericklima-ca/nuntio.nvim",
  ft = { "http", "rest" },
  cmd = { "Nuntio", "NuntioFormat" },
  opts = {}, -- or { transport = "native" } when `nuntio` binary is installed
  keys = {
    { "<leader>rr", "<cmd>Nuntio run<cr>", desc = "Run HTTP Request", mode = { "n", "v" } },
    { "<leader>ra", "<cmd>Nuntio run_all<cr>", desc = "Run All HTTP Requests" },
    { "<leader>rp", "<cmd>Nuntio replay<cr>", desc = "Replay HTTP Request" },
    { "<leader>rt", "<cmd>Nuntio toggle<cr>", desc = "Toggle HTTP Response" },
    { "<leader>rv", "<cmd>Nuntio response<cr>", desc = "View Request Response" },
    { "<leader>rl", "<cmd>Nuntio last<cr>", desc = "View Latest Response" },
    { "<leader>rw", "<cmd>Nuntio focus<cr>", desc = "Focus HTTP Response" },
    { "<leader>rh", "<cmd>Nuntio history<cr>", desc = "HTTP Response History" },
    { "<leader>rd", "<cmd>Nuntio diff<cr>", desc = "Diff HTTP Responses" },
    { "<leader>rq", "<cmd>Nuntio close<cr>", desc = "Close HTTP Response" },
    { "<leader>rf", "<cmd>Nuntio find<cr>", desc = "Find HTTP Request" },
    { "<leader>re", "<cmd>Nuntio env<cr>", desc = "Select HTTP Environment" },
    { "<leader>ri", "<cmd>Nuntio inspect<cr>", desc = "Inspect HTTP Request" },
    { "<leader>rc", "<cmd>Nuntio curl<cr>", desc = "Copy Request as cURL" },
    { "<leader>rC", "<cmd>Nuntio from_curl<cr>", desc = "Paste Request from cURL" },
    { "<leader>rF", "<cmd>Nuntio format<cr>", desc = "Format HTTP Document" },
    { "<leader>rj", "<cmd>Nuntio cookies<cr>", desc = "Manage Cookie Jar" },
    { "<leader>rs", "<cmd>Nuntio scratchpad<cr>", desc = "Open HTTP Scratchpad" },
    { "]r", "<cmd>Nuntio next<cr>", desc = "Next HTTP Request", ft = { "http", "rest" } },
    { "[r", "<cmd>Nuntio prev<cr>", desc = "Previous HTTP Request", ft = { "http", "rest" } },
  },
}
```

</details>

<details>
<summary>Manual binary downloads &amp; build from source (Cargo)</summary>

Download archives (`Windows x64`, `macOS ARM64/Intel`, `Linux x64/ARM64`) and `SHA256SUMS.txt` from [GitHub Releases](https://github.com/ericklima-ca/nuntio.nvim/releases), or build from source:

```bash
# Linux / macOS
cargo install --path cli --locked
```

```powershell
# Windows PowerShell (full HTTP + gRPC; requires Rust MSVC + CMake)
$env:AWS_LC_SYS_PREBUILT_NASM = "1"
cargo install --path cli --locked

# Windows HTTP-only (no gRPC, no CMake/NASM needed)
cargo install --path cli --no-default-features --locked
```

</details>

---

## Response Lifecycle & Navigation

Nuntio separates **executing a request** from **viewing a response**. Non-idempotent requests (`POST`, `PATCH`, `DELETE`) are never re-sent when inspecting responses.

- **Close and Reopen Safely**: Press `q` or run `:Nuntio close` to hide the response window without losing your selected response, active tab, or active filter. Run `:Nuntio open` or `:Nuntio toggle` to restore the exact same state.
- **Preserve Editor Focus**: By default (`focus_on_run = false`, `focus_on_open = false`), running or opening a response keeps your cursor in the `.http` buffer. Use `:Nuntio focus` to jump into the response window, and `q` to return to the originating editor window.
- **Inspect Any Request's Latest Response**: Move the cursor onto any request in a file and run `:Nuntio response` (`<leader>rv`) to view that request's most recent response from session history without contacting the server.
  - Requests are matched using source identity, content fingerprint (method, URL template, headers, body), explicit `# @name`, and position.
  - Requests sharing the same URL with different headers or bodies remain distinct, and matches survive line insertions/deletions.
  - Ambiguous matches (e.g. duplicate `# @name` definitions after edits) are never guessed silently; Nuntio notifies you and opens a selector with the matching candidates.
- **Browse History**: Use `:Nuntio history` (all responses) or `:Nuntio history request` (current request only), or step backward/forward inside the response window with `[r` and `]r`. Every view tab, copy action, filter, and diff stays locked to the selected historical execution.

---

## Configuration

`require("nuntio").setup({})` provides a restrained, keyboard-first experience out of the box.

```lua
require("nuntio").setup({
  -- Execution & environments
  default_env = "dev",
  environment_scope = "b",        -- "b" (per-buffer) or "g" (global)
  transport = "curl",             -- "curl" (default) or "native" (standalone `nuntio` binary)
  native_path = "nuntio",         -- Path to standalone `nuntio` binary when transport = "native"
  curl_path = "curl",
  timeout = 60000,                -- Request timeout in milliseconds
  additional_curl_args = {},
  auto_run_dependencies = true,

  -- Interface & interaction
  ui = {
    preset = "minimal",           -- "minimal" (default), "compact", or "detailed"
    icons = true,                 -- true/"minimal" (default), false (ASCII), "emoji" (little emojis), or "nerd" (Nerd Fonts)

    response = {
      layout = "split",           -- "split" or "float"
      position = "right",         -- "right", "below", "left", or "above" (for split layout)
      width = 0.45,               -- Fraction (0-1) or column count
      height = 0.45,              -- Fraction (0-1) or line count
      auto_open = true,           -- Automatically show response when a request finishes
      focus_on_open = false,      -- Focus response window on :Nuntio open / toggle / last / response
      focus_on_run = false,       -- Focus response window when a request finishes
      remember_view = true,       -- Remember active view tab across responses and reopenings
      default_view = "body",      -- "body", "headers", "all", "stats", "raw", "chain", "tests"
      max_size = 1048576,         -- Truncate rendered payloads above 1 MB (raw body kept for copy/filter)
      show_header = true,         -- Show request title, sanitized endpoint, status, duration, and size
    },

    winbar = {
      enabled = true,
      responsive = true,          -- Width-aware wide / compact / narrow layouts
      show_request_name = true,
      show_status = true,
      show_duration = true,
      show_size = true,
      show_env = false,
      show_history_position = false,
      compact = false,
    },

    document = {
      separators = false,         -- Horizontal rules above ### lines (true in "detailed" preset)
      run_hint = "active",        -- "active", "all", "none", or false
      execution_status = true,    -- Inline status on request headers (e.g. "200 · 42ms")
      highlight_active_request = true, -- Subtle gutter markers for active and displayed requests
    },

    keymaps = {
      enabled = true,             -- Set false to disable all response buffer mappings
      close = "q",
      help = "?",
      next_view = "<Tab>",
      prev_view = "<S-Tab>",
      select_view = "gV",
      next_history = "]r",
      prev_history = "[r",
      filter = "gF",
      filter_clear = "gX",
      history = "gH",
      diff = "gD",
      copy_body = "gy",
      copy_headers = "gh",
      copy_curl = "gY",
      replay = "gR",
    },

    picker = "auto",              -- "auto", "telescope", "snacks", "fzf_lua", "builtin", "ui_select"
    find_scope = "buffer",        -- "buffer" or "workspace"
  },

  -- Built-in zero-binary Language Server (LSP)
  lsp = {
    enable = true,
    diagnostics = true,
    completion = true,
    hover = true,
    document_symbols = true,
  },

  -- Load testing (:Nuntio load)
  load = {
    defaults = { requests = 100, concurrency = 10 },
    curl = { max_concurrency = 50, max_requests = 5000, max_duration = 300 },
    client_bound_threshold = 0.3,
  },

  -- OpenAPI integration (:Nuntio endpoints, :Nuntio openapi)
  openapi = {
    auto_discover = true,
    spec = nil,                   -- Optional path, URL, or list of paths/URLs
    base_url_var = "BASE",
    diagnostics = true,
    allow_insecure_http = false,  -- Refuse sending spec credentials over http:// unless opted in
    auto_fetch_remote = false,    -- Require explicit trust/config before background fetching remote # @openapi URLs
    trust_localhost = true,       -- Automatically trust localhost / 127.0.0.1 OpenAPI URLs
    sources = {
      -- Per-URL or per-origin OpenAPI spec credentials (strictly OS env vars, separate from API request creds)
      -- ["https://api.example.com/openapi.json"] = {
      --   auth = { type = "bearer", env = "DOCS_TOKEN" },
      --   -- Or custom header: { type = "header", name = "X-Docs-Token", env = "DOCS_TOKEN" }
      --   -- Or basic auth:    { type = "basic", user_env = "DOCS_USER", pass_env = "DOCS_PASS" }
      -- },
    },
  },
})
```

### Appearance Presets

Presets only change presentation; they never alter HTTP execution behavior. Explicit user options always override preset defaults (`defaults < preset < explicit options`).

| Preset | Best For | Presentation Summary |
|---|---|---|
| `minimal` *(default)* | Everyday development | Restrained document view (no separator clutter), request header, full responsive winbar, active-request hint. |
| `compact` | Narrow splits & small terminals | Compact winbar, hides request header block and payload size, disables active hints to maximize content space. |
| `detailed` | Debugging & multi-env workflows | Displays environment and history position `[2/5]`, enables subtle horizontal separators in `.http` documents. |

### Metric Formatting Conventions

All durations and payload sizes share unified formatters across inlays, response headers, winbars, history, and stats:

- **Durations**: `42ms`, `850ms`, `1.24s`, `2.60s`, `1m 12s`.
- **Payload sizes**: Decimal SI units (`1 KB = 1,000 B`, `1 MB = 1,000 KB`): `36 B`, `1.2 KB`, `245 KB`, `1.4 MB`.
- **Secret redaction**: Embedded URL credentials (`user:pass@host`) and sensitive query parameters (`token`, `api_key`, `secret`, `password`, etc.) are automatically masked as `***` in decorative headers and history views.

---

## Commands & Keymaps

### User Commands

Tab completion is supported for subcommands, view names (`:Nuntio view <Tab>`), scopes (`:Nuntio find <Tab>`, `:Nuntio history <Tab>`), and load options.

| Command | Action |
|---|---|
| `:Nuntio run` | Execute request under cursor (or visual selection) |
| `:Nuntio run_all` | Execute all requests in the current buffer sequentially |
| `:Nuntio replay` | Re-execute the latest request from any buffer |
| `:Nuntio open` | Open the selected response without executing HTTP |
| `:Nuntio close` | Close the response window while preserving state |
| `:Nuntio toggle` | Toggle response window visibility |
| `:Nuntio focus` | Focus the response window (opens it if closed) |
| `:Nuntio response` | Show the latest response for the request under cursor |
| `:Nuntio last` | Show the latest executed response |
| `:Nuntio view [name]` | Switch response view (`body`, `headers`, `all`, `stats`, `raw`, `chain`, `tests`), or open view picker |
| `:Nuntio history [scope]` | Browse response history (`all` default, or `request` for current request) |
| `:Nuntio diff` | Compare the selected response against the previous response |
| `:Nuntio filter` | Open interactive live response filter (JQ / JSONPath) |
| `:Nuntio filter_clear` | Clear active filter on the selected response |
| `:Nuntio explore` | Open contextual JSON Explorer actions at cursor (or tree view) |
| `:Nuntio json_tree` | Open interactive collapsible JSON Tree Explorer |
| `:Nuntio json_path` | Copy JSONPath under cursor to clipboard |
| `:Nuntio generate_tests` | Generate smart `# @assert` checks from the active response |
| `:Nuntio endpoints [spec]` | Browse OpenAPI endpoints grouped by tag and insert/run requests |
| `:Nuntio openapi [arg]` | Load, `status`, `reload`, `clear`, `auth [url]`, or `trust [url]` OpenAPI specification |
| `:Nuntio help` | Open contextual help popup for the current buffer |
| `:Nuntio inspect` | Preview resolved request and cURL command without sending |
| `:Nuntio curl` | Copy request under cursor as an executable `curl` command |
| `:Nuntio from_curl` | Convert clipboard or pasted `curl` command into `.http` format |
| `:Nuntio env` | Switch active environment |
| `:Nuntio find [scope]` | Fuzzy-search requests (`buffer` or `workspace`) |
| `:Nuntio format` / `:NuntioFormat` | Format current `.http` document with the built-in LSP formatter |
| `:Nuntio next` / `:Nuntio prev` | Jump cursor to next / previous request block |
| `:Nuntio scratchpad` | Open a scratchpad `.http` buffer with sample requests |
| `:Nuntio cookies` | Inspect or clear the session cookie jar |
| `:Nuntio clear_history` | Clear stored response history |
| `:Nuntio lsp_restart` | Restart in-process language server sessions |
| `:Nuntio load [opts]` | Load test request or scenario under cursor (`requests=`, `iterations=`, `concurrency=`, `duration=`, `timeout=`) |
| `:Nuntio cancel` | Cancel a running load test or in-flight requests |

### Response Window Keymaps

Inside the response buffer (`nuntio://response`), standard Vim navigation (`h/j/k/l`, `w/b/e`, `{`/`}`, `v`/`V`, `y`, `/`, `f`/`F`, folds, `gx`, `<Esc>`) is fully preserved. Set any action to `false` under `ui.keymaps` to disable it, or set `ui.keymaps.enabled = false` to disable all defaults.

| Key | Action |
|---|---|
| `<Tab>` / `<S-Tab>` | Next / previous response view |
| `gV` | Select response view interactively |
| `[r` / `]r` | Previous / next historical response |
| `gF` | Open live response filter (JQ / JSONPath) |
| `gX` | Clear response filter |
| `gy` | Copy complete response body (filtered when a filter is active) |
| `gh` | Copy response headers |
| `gY` | Copy originating request as cURL |
| `gJ` | Open JSON Explorer actions / tree at cursor |
| `gp` | Copy JSONPath at cursor |
| `gA` | Generate `# @assert` tests from response |
| `gH` | Open response history |
| `gD` | Compare selected response against previous |
| `gR` | Replay latest request |
| `?` | Show contextual help |
| `q` | Close response window |

---

## Colorscheme Customization

Nuntio defines semantic highlight groups using `default = true` linked to standard Neovim groups (`DiagnosticOk`, `DiagnosticInfo`, `DiagnosticWarn`, `DiagnosticError`, `Title`, `Comment`, `Identifier`, `FloatBorder`, `WinBar`, `StatusLine`), and automatically re-applies defaults on `ColorScheme` events without overwriting your overrides.

Key groups you can customize in your colorscheme or `init.lua`:

- **Status classes**: `NuntioStatus1xx`, `NuntioStatus2xx`, `NuntioStatus3xx`, `NuntioStatus4xx`, `NuntioStatus5xx`, `NuntioStatusError`
- **Assertions**: `NuntioAssertPass`, `NuntioAssertFail`
- **Methods**: `NuntioMethodGet`, `NuntioMethodPost`, `NuntioMethodPut`, `NuntioMethodPatch`, `NuntioMethodDelete`, `NuntioMethodHead`, `NuntioMethodOptions`
- **Response chrome**: `NuntioWinbarActive`, `NuntioWinbarInactive`, `NuntioWinbarMeta`, `NuntioWinbarFilter`, `NuntioResponseTitle`, `NuntioResponseSection`, `NuntioResponseEndpoint`, `NuntioResponseRule`
- **Document markers**: `NuntioActiveSectionLine`, `NuntioDividerIcon`, `NuntioDividerText`, `NuntioSharedDelimiter`, `NuntioSharedKeyword`, `NuntioActiveRequest`, `NuntioDisplayedRequest`, `NuntioDivider`, `NuntioRunHint`, `NuntioInlayMeta`

---

## Migration Guide

Existing v1.0 configurations continue to work through automatic compatibility aliases:

| Legacy Option / Command | Recommended Replacement |
|---|---|
| `ui.display_mode` | `ui.response.layout` |
| `ui.split_direction` | `ui.response.position` |
| `ui.width` / `ui.height` | `ui.response.width` / `ui.response.height` |
| `ui.default_view` | `ui.response.default_view` |
| `ui.max_response_size` | `ui.response.max_size` |
| `ui.winbar = false` | `ui.winbar = { enabled = false }` |
| `inlay_icons` | `ui.document.execution_status` |
| `dividers = { enabled = true, ... }` | `ui.document = { separators = true, ... }` (or `ui.preset = "detailed"`) |
| `:Nuntio toggle_view` | `:Nuntio toggle` (window visibility) and `:Nuntio view [name]` (tab selection) |

---

## Interactive Tools

### OpenAPI Integration (`:Nuntio endpoints`, `:Nuntio openapi`)

Discover, browse, and validate against OpenAPI 3.x and Swagger 2.0 specifications (`openapi.json`, `openapi.yaml`, `openapi.yml`, `swagger.json`, or live `https://.../openapi.json` URLs):

- **Auto-discovery & directives**: Automatically discovers specs in the workspace (`opts.openapi.auto_discover = true`), or attach a specific file/URL per buffer with `# @openapi ./openapi.yaml` or `:Nuntio openapi https://api.example.com/openapi.json`.
- **Authenticated spec retrieval**: Configure per-URL or per-origin credentials in `opts.openapi.sources` using OS environment variables (`bearer`, custom `header`, `basic`, or `headers` map), or set in-memory session credentials on demand via `:Nuntio openapi auth [url]`. Spec credentials are strictly isolated from `.http` request variables and never written to disk or passed in `curl` CLI arguments.
- **Hardened transport & diagnostics**: Runs `curl -q -sS -K -` (credentials via stdin, `.curlrc` disabled), validates HTTP `401`/`403` and HTML SSO login pages before parsing, blocks HTTPS-to-HTTP redirect downgrades, never forwards auth headers across origins, caches failed fetches to prevent LSP retry storms, and requires trust (`:Nuntio openapi trust`, `:Nuntio endpoints`, or `opts.openapi.sources`) before background-fetching remote `# @openapi` URLs.
- **Interactive endpoint browser (`:Nuntio endpoints`)**: Grouped by tag with fuzzy filtering, live generated request preview (`<C-p>`), `<CR>` to insert a ready-to-run `.http` request (with `{param}` -> `{{param}}`, required headers/auth, and schema-generated JSON body), `<C-r>` to run immediately, and `<C-y>` to copy.
- **Schema-aware LSP**: Endpoint path completion, query/header parameter completion, JSON request-body property & enum completion, rich Markdown hover docs on endpoints and body fields, and non-intrusive schema diagnostics (deprecated notices, missing required params/fields, type & enum validation).
- **Zero mandatory dependencies**: JSON specs parse natively; YAML specs use `yq`, `python3` (PyYAML), or `ruby` when available and fall back to a built-in pure-Lua YAML parser.

### OpenAI-compatible request presets

- **Chat Completions** (`req:chat-completions`) starts a `POST /v1/chat/completions` request with a `messages` array and an editable user prompt.
- **Responses** (`req:responses`) starts a `POST /v1/responses` request with editable text `input`.

Set `{{openaiBaseUrl}}` to the server base URL before `/v1` and `{{openaiModel}}` to a model available on that server. For bearer auth, set `{{openaiToken}}` and uncomment the header in Neovim or turn on **Bearer auth** in the TUI preset form.

In Neovim, complete the snippet at the start of a request, or invoke completion on a blank body line of a matching `POST` to fill just the JSON. In the TUI, choose a **Preset** in **Quick Builder** (`N`), or press `B` in the **Body** tab of a matching request with an empty body. Press `Ctrl-s` in the Body Editor to apply the JSON to the draft, or `Esc` to cancel.

### Interactive JSON Explorer (`gJ`, `gp`, `:Nuntio explore`, `:Nuntio json_tree`)

Inspect and act on JSON fields directly from both **Body** and **All** views:

- **Live JSONPath breadcrumb**: Moving the cursor inside a JSON response displays the exact JSONPath (`$.items[0].price`) in the response statusline.
- **Contextual actions (`gJ`)**: Copy JSONPath (`y`), copy raw/formatted value (`v`), insert `# @assert` into the originating request (`a`), extract `# @env-json-key` + export to session (`e`), copy chain reference `{{req.response.body.$.path}}` (`c`), filter to field or array projection (`f`), or launch the collapsible **JSON Tree Explorer** (`t`).
- **Quick copy (`gp` / `:Nuntio json_path`)**: Copy the exact JSONPath under the cursor directly to your clipboard.

### Automatic Assertion Generation (`gA`, `:Nuntio generate_tests`)

Turn successful API responses into executable `# @assert` regression checks:

- Suggests `status == <code>`, `header Content-Type contains <mime>`, and structural JSON `exists` checks (including representative array items and stable boolean/status flags).
- Automatically recognizes volatile values (UUIDs, ISO/epoch timestamps, JWTs, hashes, tokens, request IDs) so it never embeds brittle values or sensitive secrets in generated assertions.
- Performance thresholds (`duration < <ms>`) are explicitly **opt-in** (unchecked by default) and editable (`e`) before inserting.
- Interactive checklist (`<Space>` toggle, `e` edit, `a`/`n`/`d` selection controls, `<CR>` insert deduplicated assertions directly above the originating request, `y` copy).

### Fuzzy Request Picker

- `:Nuntio find buffer` searches the current file; `:Nuntio find workspace` scans all `*.http` / `*.rest` files in your project.
- Press `<Tab>` inside the picker to toggle between buffer and workspace scope, `<CR>` to jump, and `<C-r>` / `<C-e>` to execute immediately.

### Live Response Filter (JQ / JSONPath)

1. Press `gF` in the response window (or run `:Nuntio filter`).
2. Enter a JSONPath (`$.users[0].name`) or JQ expression (`.items[] | {id, title}`). Completion follows the response structure; use `<C-n>` or `<C-Space>` to open it, `<Tab>` / `<S-Tab>` to accept or navigate, and `<C-p>` / `<C-n>` while the menu is open to navigate candidates. Parsing is capped at 256 KiB by default; raise `filter.completion.max_response_bytes` for larger responses.
3. Press `<CR>` to apply, `<C-y>` to yank the expression for chaining, or `<Esc>` to cancel.
4. Press `gX` (or `:Nuntio filter_clear`) to clear the filter on the selected response.

Valid filters that return no values display and copy `[]`; they do not fall back
to the unfiltered response. Completion traverses at most
`filter.completion.max_array_samples` array elements when inferring wildcard
properties. The array wildcard remains available even when the candidate limit
is small. Standalone jq functions such as `length`, `keys`, and `type` use the
optional `jq` executable. Nested wildcards sample at most the configured limit
at each stage; coverage describes the last sampled stage among the sampled
parent nodes. Expressions outside the native JSONPath subset are evaluated with
optional jq. Evaluation uses the real `jq` executable; completion uses a
lightweight structural inference engine and does not execute jq. Completion
does not require jq, but evaluating jq expressions does.

Jq completion follows the current input through supported nested pipelines:

```jq
.itens | map({
.itens | sort_by(.
.itens | map({name: .
.itens |= map({
```

In constructors, completion inserts shorthand keys (and escapes special keys);
commas reopen the menu and previously selected shorthand keys are omitted.
Nested constructors retain their input, while `|=` uses the selected value and
`=` uses the original input. Completion also works in literal `has()` and
`getpath([...])` key arguments and for array indices and iterators. It is
triggered automatically in applicable contexts, including `.`, `{`, `,`,
`(`, `:`, and `[`, or manually via the keys above. It does not complete inside
ordinary strings.

Supported argument contexts are `map`, `map_values`, `select`, `sort_by`,
`group_by`, `unique_by`, `min_by`, `max_by`, and the one-argument array forms
of `any` and `all`. Simple `map` object constructors, `select`, `sort_by`,
`unique_by`, `min_by`, and `max_by` also provide output structure for
subsequent stages. `group_by` argument completion is supported, but its output
shape is deliberately unknown because group membership cannot be recovered
structurally. Dynamic paths, arbitrary functions, generator overloads, and
complex output expressions are not inferred; unsupported contexts yield no
structural suggestions and do not limit jq evaluation. After sorting,
deduplication, or filtering changes an array's possible positions, completion
still samples element properties but does not infer a specific index. Object
values that may emit multiple results are not inferred. Completion respects
`filter.completion` settings (`enabled`, `auto_trigger`, `max_items`,
`max_array_samples`, `max_response_bytes`, preview and masking options);
token and nesting limits additionally bound inference. Incomplete jq input
keeps the last valid preview.

### Document Formatter

Format `.http` files via `gq`, `vim.lsp.buf.format()`, `:Nuntio format`, or `:NuntioFormat`. Uppercases HTTP methods, normalizes header colons, indents JSON payloads with 2 spaces, and preserves embedded `{{variables}}`.

---

## Environments & Secrets

Environment files are merged from the workspace root down to the request's folder, so closer files win. Files above the workspace root are ignored.

The workspace root is the folder opened in `nuntio tui`. In Neovim and `nuntio run`/`load`, it is the nearest folder containing `.git` or `nuntio.toml`. If there is none, only the request's own folder is searched; add an empty `nuntio.toml` to a parent folder to include its files.

| Format | File Pattern | Typical Use Case |
| :--- | :--- | :--- |
| **JetBrains Public JSON** | `http-client.env.json` | Committed to Git; public URLs and environment profiles (`dev`, `staging`, `prod`) |
| **JetBrains Private JSON** | `http-client.private.env.json` | Gitignored; API keys, client secrets, tokens |
| **Standard Dotenv** | `.env`, `.env.<env>` | Team defaults (`.env`) or target environments (`.env.dev`, `.env.prod`) |
| **Private Dotenv Overrides** | `.env.local`, `.env.<env>.local`, `.env.private` | Local gitignored developer secrets |
| **OS Environment Variables** | `export KEY=val` | Shell-exported credentials |
| **Interactive In-Editor Secret** | `# @secret <name>` | Masked prompt; never touches disk |

**Precedence (lowest to highest)**: OS env $\rightarrow$ `.env` $\rightarrow$ `.env.<env>` $\rightarrow$ `.env*.local`/`.env.private` $\rightarrow$ `http-client.env.json` $\rightarrow$ `http-client.private.env.json` $\rightarrow$ in-file `@var = value` $\rightarrow$ interactive `# @prompt` / `# @secret`.

> `# @secret` values stay in memory for the current session and are never written to disk. `# @prompt` values and tokens exported with `# @env-json-key` / `# @env-header-key` are saved to `stdpath("data")/nuntio_globals.json` so they survive restarts. Use `# @secret` for anything sensitive.

---

## Syntax Cheatsheet

### 1. Shared Defaults (`### Shared`)

```http
### Shared
User-Agent: nuntio.nvim/1.0
Authorization: Bearer {{SECRET_API_TOKEN}}
X-Environment: {{ENV_NAME}}
```

### 2. Variables & Built-in Dynamic Generators

```http
@baseUrl = https://api.example.com
@apiVersion = v1

POST {{baseUrl}}/{{apiVersion}}/orders
Content-Type: application/json

{
  "order_id": "{{$uuid}}",
  "created_at": "{{$isoTimestamp}}",
  "nonce": {{$randomInt 1000 9999}}
}
```

### 3. Request Chaining & Dependency Graphs

```http
### Login
# @name auth
POST {{baseUrl}}/login
Content-Type: application/json

{ "username": "admin", "password": "{{admin_pass}}" }

### Fetch Protected Profile (Auto-runs 'auth' first if not yet run)
GET {{baseUrl}}/profile
Authorization: Bearer {{auth.response.body.$.access_token}}
```

Request names are scoped to their `.http` document. Duplicate explicit `# @name`
declarations are errors; references to undefined or ambiguous names are diagnosed
and blocked before any dependent request is sent. Headings remain usable as
backward-compatible aliases when unique, but duplicate headings are ambiguous
only when referenced. Explicit names and headings share one namespace, so a
collision between different requests is also ambiguous. Identical names in
separate documents are independent, and rerunning a request replaces only that
request's response. Visual selections queue the selected requests (and may
auto-run prerequisites), while references are validated against the entire
document. Reusing an earlier
response for chaining requires an exact match to the current declaration,
including block-local variables; edits that
change its content or location require re-executing it. Responses produced
while a declaration's effective name conflicted must also be re-executed after
the conflict is removed. Historical response browsing retains its separate,
best-effort matching behavior.

### 4. Simplified Multipart Form-Data

```http
POST {{baseUrl}}/upload
Content-Type: multipart/form-data

title = Quarterly Financial Report
author = Finance Team
file = < ./data/report.pdf; type=application/pdf
```

### 5. Custom cURL Flags

```http
# @curl-location
# @curl-connect-timeout 10
# @curl-insecure
# @no-cookie-jar
GET https://self-signed.local/data
```

### 6. Response Assertions (`# @assert`)

```http
### Create user
# @assert status == 201
# @assert header Content-Type contains application/json
# @assert body $.id exists
# @assert body $.name == "{{userName}}"
# @assert body $.tags contains admin
# @assert duration < 500
POST {{baseUrl}}/users
Content-Type: application/json

{ "name": "{{userName}}", "tags": ["admin"] }
```

Syntax: `# @assert <subject> [arg] <operator> [value]`

| Subject | Argument | Actual value |
|---|---|---|
| `status` | — | HTTP status code |
| `header` | header name (case-insensitive) | header value |
| `body` | optional JSONPath (`$.items[0].id`) | JSON field, or raw body when omitted |
| `duration` | — | total request time in ms |

Operators: `==`, `!=`, `>`, `<`, `>=`, `<=`, `contains`, `!contains`, `matches` (Lua pattern), `exists`, `!exists`.

- Assertions under `### Shared` apply to every request in the file.
- HTTP status classes and assertion outcomes are reported separately: a request expecting `status == 404` displays HTTP `404` alongside a passing assertion badge (`✔ 1/1`).
- Assertions run on the original response before `# @jq` transforms it.

---

## Server-Sent Events

Run the request as usual with `Accept: text/event-stream`.
For a ready-to-run request against Wikimedia's public stream, open [examples/sse.http](examples/sse.http).

```http
GET {{baseUrl}}/events
Accept: text/event-stream
```

The response pane shows the SSE fields as they arrive. Once the server responds with `Content-Type: text/event-stream`, the stream stays open until the server closes it or you run `:Nuntio cancel`. The captured body is saved in response history. Long streams retain the latest `ui.response.max_size` bytes.

## Load Testing

Run `:Nuntio load` on a request to send it repeatedly at a configured concurrency:

```http
### Search under load
# @load requests=500 concurrency=20
# @data ./products.csv mode=random
# @assert status == 200
# @assert duration < 800
GET {{baseUrl}}/products/{{data.sku}}?store={{data.store}}&i={{$iteration}}
```

- **Settings**: `# @load requests=N concurrency=C`, `duration=30s`, `timeout=5000`. Command arguments override directives (`:Nuntio load requests=50 concurrency=5`).
- **Per-iteration values**: `{{$uuid}}`, `{{$randomInt}}`, `{{$iteration}}`, `{{$vu}}`, `{{$vuIteration}}`, and CSV/JSON `# @data` rows (`circular`, `sequential`, `random`, `unique`).
- **Scenarios & mixes**: Combine named requests with `# @scenario`, `# @steps`, `# @think`, and `# @load-mix` with per-virtual-user isolated chaining and cookie jars.
- **Report controls**: `<C-c>` cancels, `R` reruns, `?` shows help, `q` closes. Load runs never overwrite response history or your selected HTTP response.
- **curl backend limits**: Hard caps (`max_concurrency = 50`, `max_requests = 5000`, `max_duration = 300s`) and client-bound overhead detection keep results honest; use [oha](https://github.com/hatoo/oha), [vegeta](https://github.com/tsenart/vegeta), or [k6](https://k6.io) for thousands of req/s.

---

## Standalone TUI & CLI (`nuntio`) — Beta (In Development)

> [!NOTE]
> The standalone TUI and CLI are currently in **Beta (active development)**. Core workflows are functional, while UI polish, keybindings, and CLI ergonomics continue to evolve. Prebuilt binaries for Windows, macOS, and Linux are built via [`.github/workflows/release.yml`](.github/workflows/release.yml) on `v*` tags (and manual workflow runs), or you can build locally from source with Rust/Cargo.

The repository includes a standalone Rust binary under [cli/](cli/) tested across **Linux, macOS, and Windows**. It consumes the exact same `.http` / `.rest` files and environment hierarchy as `nuntio.nvim`, and also powers Neovim's optional `transport = "native"` backend. See [Installation](#installation) for the one-line installer, prebuilt archives, or Cargo build instructions.

### Launching the Standalone TUI

```bash
# Launch TUI (restores last safe session if enabled, otherwise opens Welcome & Workspaces hub)
nuntio tui

# Open a Nuntio-managed Personal local workspace directly (no project required)
nuntio tui --workspace personal

# Open a directory or single .http/.rest file directly
nuntio tui ./examples/
nuntio tui ./examples/demo.http
nuntio tui ./examples/ --env staging

# Open a registered project by alias
nuntio tui --project catalog
```

Execution in the TUI is strictly explicit: browsing requests, switching tabs, using Jump Mode, saving requests, switching environments, inspecting history, or restoring a saved session **never** sends HTTP requests. Similarly, executing a modified request never saves it implicitly.

### TUI Workbench Keyboard Navigation

Defaults provide explicit **Normal**, **Insert**, and **Jump** modes with Vim-friendly and arrow-key navigation (customizable in `~/.config/nuntio/keybindings.toml`; see [examples/config/keybindings.toml](examples/config/keybindings.toml)). Iconography can be configured via `[tui.icons] mode = "nerd" | "unicode" | "ascii" | "none"` in `~/.config/nuntio/config.toml`:

| Key | Action |
| --- | --- |
| `j` / `k` / `↑` / `↓` | Move selection or scroll vertically |
| `h` / `l` / `←` / `→` | Switch inspector tabs or collapse/expand tree nodes |
| `Tab` / `Shift-Tab` / `1`–`3` | Switch focused panel (Workspace, Request, Response) |
| `Ctrl-o` | **Jump Mode** — display unique prefix-free hints over visible targets for 1-key focus (`Esc` cancels; never executes requests) |
| `:` or `Ctrl-p` then `>` | Open **`Nuntio Commands`** — searchable unified contextual command palette (`Ctrl-g` category filter, flat 4-tier fuzzy search, dimmed unavailable actions with explicit reasons, preserves originating request context) |
| `Ctrl-p` | Fuzzy-find any request in the workspace |
| `Ctrl-n` / `Ctrl-w` | Open new blank request draft tab (auto-opens Personal workspace from Welcome) / close active tab (prompts if modified) |
| `Ctrl-l` / `m` | Edit URL inline with `{{var}}` autocomplete (secrets always masked) & cURL paste-as-data / pick HTTP or gRPC method |
| `Ctrl-s` | **Lossless, conflict-aware Save** back to `.http` source (preserves comments, unknown directives, `### Shared`, CRLF/LF, and sibling blocks; detects external edits via SHA-256 and opens `Cancel / Reload / Save as Copy` conflict modal — never silently overwrites) |
| `\` / `Ctrl-b` / `z` | Toggle Stacked ↔ Side-by-Side layout / toggle Workspace sidebar (Distraction-Free mode) / maximize focused panel |
| `Alt-1`–`Alt-6` | Switch primary navigation rail destination (`Workspaces`, `Environments`, `History`, `Catalog`, `Sessions`, `Settings`) |
| `Enter` | Open/inspect selection, toggle tree node, or edit item (`Params`, `Auth`, `Headers`, `Tests`, `Variables`) |
| `/` | Contextual search (Workspaces, Tree, Response, History, SSE Events) |
| `r` | Execute selected request explicitly (prompts on chained dependencies, `# @prompt`/`# @secret`, protected environments, or destructive ops) |
| `c` | Cancel active execution or SSE stream |
| `A` | Open Active Requests / Streams drawer (`Enter` inspect, `c` cancel selected, `C` cancel all active) |
| `e` | Open request source at exact line in external editor (`config.general.editor` → `$VISUAL` → `$EDITOR`) |
| `Ctrl-e` | Open **in-TUI syntax-highlighted multi-line Body Editor** (`Ctrl-s` apply draft body, `Ctrl-f` format JSON, `Ctrl-o` pick file, `Ctrl-z`/`y` undo/redo, `F2`/`Alt-s` cycle syntax) |
| `N` | New scratchpad request with optional presets, or **Paste cURL** import (`Ctrl-t` switches modes) |
| `J` | Open **Workspace & Environment-Isolated Cookie Jar Inspector** (`v` reveal/mask values, `/` filter, `d` delete, `D` clear isolated jar, `r` reload) |
| `L` (or `r` on `# @load`/`# @scenario`) | Launch **embedded Load Benchmark TUI** (`# @load` / `# @data` / `# @scenario` / `# @load-mix`): edit temporary options in the Request **`Load`** tab (`Enter`/`u`), confirm, and inspect live progress, throughput, latency/TTFB percentiles, histogram, `Scenarios` & `Errors` tabs right in the Response panel (`c` cancel, `y` copy, `x` export JSON) |
| `O` | Open **OpenAPI / Swagger Explorer** (auto-discovers workspace specs or prompts for a local path / `http(s)://` URL; persisted per workspace with offline cache under `~/.cache/nuntio/openapi/`; `Enter` generates draft request, `Ctrl-y` copies `.http`, `Ctrl-r` refreshes, `Ctrl-l` loads another file/URL) |
| `[` `]` / `{` `}` | Resize sidebar width / adjust Request–Response split (mouse drag-resize, hover-scroll, and clickable chrome/tabs/rows also supported) |
| `C` | Copy selected request as a POSIX-quoted `curl` command (secrets redacted by default unless `v` revealed) |
| `E` | Open Environment Manager & variable provenance inspector (`v` temporary secret reveal, `a`/`d`/`X` session overrides; includes `# @env-json-key`/`# @env-header-key` exported vars) |
| `p` | Open Welcome & Workspaces Hub (`j`/`k` + `Enter` open any listed workspace: local, opened this session, or registered; `P` Personal workspace, `a` register project, `.` open CWD, `r` rename, `d` delete a local workspace or take a project or folder off the list without touching its files) |
| `H` | Open paginated persistent SQLite Execution History (`Enter` inspect read-only, `D` diff) |
| `S` | Open Settings & configuration provenance (`T` cycle theme live, `t` switch HTTP transport `Native ↔ Curl` explicitly) |
| `f` / `X` | Open **inline live `jq>` filter bar** pinned above the response (live debounced filtering, `Tab` JSON key autocomplete, `↑`/`↓` saved & recent filters, `PgUp`/`PgDn` scroll response while typing, `Ctrl-s` save, `Enter` keep, `Esc` cancel) / clear filter |
| `P` / `t` / `b` / `w` | Toggle pretty JSON vs raw / interactive lazy JSON Tree (`Y` copy JSONPath) / JSON Table view (for arrays of objects) / line wrap |
| `F` / `Space` | Toggle SSE follow-tail (or favorites filter in Workspace) / toggle selected Param or Header enabled/disabled (or pause SSE display while keeping stream open) |
| `y` / `x` / `*` / `R` | Contextual copy / export raw bytes / toggle favorite / async refresh workspace from disk |
| `a` / `u` / `U` | Add parameter/header/assertion/override / reset tab draft / reset all unsaved drafts |
| `?` / `Esc` / `q` | Searchable **Keyboard Shortcuts** palette / close overlay or view / quit (press twice within 2 seconds; warns if unsaved edits would be lost; persists sanitized `[Scratchpad]` drafts under `~/.local/state/nuntio/drafts/` when `[tui] restore_drafts = true`; prompts if requests are active) |

Unsaved drafts belong to the workspace they were written in. Opening another workspace while you have some asks whether to keep them there (default), bring them along, or put them in a new local workspace. Drafts you keep are restored, with their tabs, when you return.

Deleting a local workspace moves its folder to `~/.local/share/nuntio/trash/`, with its unsaved drafts in `unsaved-drafts.http`. To restore it, move the folder back to `~/.local/share/nuntio/workspaces/`, without the date at the end of its name. Nuntio never empties the trash.

Request Composer tabs: `Params | Auth | Headers | Body | Tests | Variables | Preview | Source` (`Auth` projects `None` / `Bearer` / `Basic` / `API Key` over standard HTTP headers; `Tests` manages `# @assert` rules directly; `Body` provides structured multipart upload rows, file-include preview, and syntax-highlighted payloads; `Preview` renders non-mutating `<dynamic: $uuid>` / `<chain: ...>` placeholders and masked headers; `Source` renders syntax-highlighted `.http`/`.rest` source).
Response Workbench tabs: `Body | Headers | Stats | Tests | History | Events` (prominent status pill, timing, payload size, and pass/fail test badges sit in a dedicated status bar outside panel borders).

### Application Management Commands

Management commands never execute HTTP requests:

```bash
# Registered projects (stored in projects.toml with stable UUIDs; removing never deletes files)
nuntio project list [--json]
nuntio project add catalog ~/projects/catalog-api [--name "Catalog API"] [--env dev]
nuntio project show catalog [--json]
nuntio project rename catalog --to cat --name "Catalog Service"
nuntio project set-path cat ~/moved/catalog-api
nuntio project remove cat

# Configuration inspection, validation, and editing
nuntio config path
nuntio config show [--project catalog] [--json]
nuntio config check [--project catalog]
nuntio config edit

# Persistent SQLite execution history (privacy-first metadata by default)
nuntio history list [--project catalog] [--env dev] [--method GET] [--status 200] [--search text] [--json]
nuntio history show <execution-id-or-prefix> [--json]
nuntio history prune [--days 90] [--max-entries 10000] [--json]
nuntio history clear [--project catalog] --yes

# Load / benchmark testing (`# @load`, `# @data`, `# @scenario`, `# @load-mix`)
nuntio load examples/demo.http 20 --requests 50 --concurrency 5 [--duration 10s] [--output text|json]
nuntio load examples/demo.http shopper --output json

# OpenAPI 3.x / Swagger 2.0 inspection and `.http` request scaffolding (zero HTTP traffic)
nuntio openapi list [openapi.yaml] [--json]
nuntio openapi generate [openapi.yaml] [--filter pets] [--base-var]
```

### Application Directories & Configuration

Nuntio respects XDG conventions on Linux and macOS (`XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_CACHE_HOME`), `APPDATA`/`LOCALAPPDATA` on Windows, and explicit `NUNTIO_{CONFIG,DATA,STATE,CACHE}_DIR` overrides for isolated runs and tests. Directories are created lazily.

- **Global config**: `~/.config/nuntio/config.toml` — see [examples/config/config.toml](examples/config/config.toml)
- **Project registry**: `~/.config/nuntio/projects.toml`
- **Global env groups** (explicit project opt-in only): `~/.config/nuntio/environments.toml` — see [examples/config/environments.toml](examples/config/environments.toml)
- **Custom keybindings & themes**: `~/.config/nuntio/keybindings.toml`, `~/.config/nuntio/themes/<name>.toml` — see [examples/config/themes/custom.toml](examples/config/themes/custom.toml) (built-in themes: `default`, `light`, `terminal`, `high-contrast`)
- **Portable project config**: `<project-root>/nuntio.toml` — see [examples/nuntio.toml](examples/nuntio.toml)
- **History database & opted-in payload captures**: `~/.local/share/nuntio/history.db`, `~/.local/share/nuntio/responses/`
- **Safe session state** (no secrets, no active tasks): `~/.local/state/nuntio/session.json`

**Configuration precedence** (highest to lowest): `CLI arguments > Session overrides > Registered-project prefs > Project nuntio.toml > Global config.toml > Built-in defaults`.

**Security & privacy guarantees**:
- Global history stores **metadata only** by default (`store_request_body = false`, `store_response_body = false`, `store_headers = false`, `redact_sensitive = true`). Opted-in headers and all URLs are sanitized before persistence, and the UI distinguishes `Payload available`, `Payload truncated`, `Payload not retained`, `Payload removed by retention policy`, and `Payload unavailable`.
- Untrusted `nuntio.toml` project configs **cannot** enable payload persistence, weaken redaction, disable TLS verification (`verify_tls` remains `true`), disable production confirmations, or configure external editor commands.
- All untrusted response/header/filename text is sanitized against terminal escape-sequence injection (CSI/OSC/C0/C1/bidi) before rendering, while exact original bytes are preserved for explicit export (`x`) and `jq` filtering (`f`).

### CLI Execution Usage (`nuntio list` / `nuntio run`)

```bash
# List runnable requests with 1-based index, line number, method, and name/heading
nuntio list examples/demo.http

# Run a single-request file directly (or open an interactive TTY picker on multi-request files)
nuntio run requests.http
nuntio run examples/demo.http

# Select by positional name/heading, 1-based index, `#N`, or `<file>:<line>`
nuntio run examples/demo.http create_session
nuntio run examples/demo.http 4
nuntio run examples/demo.http '#4'
nuntio run examples/demo.http:64

# Run chained requests (auto-resolves transitive prerequisites) & supply prompt/secret vars in CI
nuntio run examples/demo.http chained_request --output json
nuntio run examples/demo.http 18 --var userName=alice --var userPass=secret

# Explicit selector flags for scripts/CI (--name, --index, --line are mutually exclusive)
nuntio run examples/demo.http --name create_session --env dev \
  --output json --timeout 10s --fail-on-http-error

# Stream live SSE responses as JSON Lines (`headers`, base64 `chunk`, `end`)
nuntio run examples/sse.http --output jsonl

# Use `--transport curl` when a request needs `# @curl-*` directives
nuntio run examples/demo.http 19 --transport curl --output json
```

| Flag (`nuntio run`) | Default | Description |
| --- | --- | --- |
| `<file> [target]` | — | `.http`/`.rest` file (or `<file>:<line>`) and optional positional name, heading, `N`, or `#N`. Omit on a multi-request file in an interactive terminal to open a filterable TTY picker on stderr (stdout stays clean for piping); non-TTY still exits `2`. |
| `--name <name>` | — | Exact, case-sensitive `# @name` or unique `### Heading` alias. |
| `--index <N>` | — | 1-based runnable request index (as shown by `nuntio list`). |
| `--line <N>` | — | 1-based line number inside the request block (equivalent to `<file>:<line>`). |
| `--env <profile>` | config / `dev` | Environment profile discovered starting from the request file's directory. |
| `--output body\|json\|jsonl` | `body` | Raw response bytes (no trailing newline), versioned JSON object (`v1` for HTTP, `v2` for gRPC, with optional `"assertions"` summary), or JSON Lines stream (`v1` for HTTP, `v2` for gRPC). |
| `--transport native\|curl` | config / `native` | Native Reqwest/Tonic client (`native`) or external `curl` compatibility mode (`curl`, HTTP only). |
| `--timeout <duration>` | config / `60s` | Total request deadline (`500ms`, `10s`, `2m`, `1h`). For gRPC, covers channel establishment, TLS, reflection, codec, and RPC execution. For HTTP SSE, default deadline covers stream establishment only; explicit `--timeout` bounds the full stream. |
| `--var KEY=VALUE` | — | Repeatable variable override / non-interactive value for `# @prompt` and `# @secret`. |
| `--no-deps` | off | Refuse to auto-execute chained prerequisites (exits `2` before sending). |
| `--fail-on-http-error` | off | Exit `4` on HTTP 4xx/5xx or completed non-OK gRPC statuses after writing the response to stdout. |
| `--no-history` | off | Skip writing execution metadata to SQLite history for this run. |
| `--proto <file>` | — | Local `.proto` file for gRPC requests (repeatable; compiled in pure Rust via `protox`, disables server reflection). |
| `--proto-import <dir>` | — | Import search directory for local `.proto` files (repeatable). |
| `--protoset <file>` | — | Precompiled binary protobuf `FileDescriptorSet` (protoset) file for gRPC requests (repeatable; disables server reflection). |

**Exit codes**: `0` completed (including HTTP 4xx/5xx and completed non-OK gRPC statuses unless `--fail-on-http-error`), `2` invalid arguments / unreadable inputs / config error / selection error / unresolved variable / dependency cycle or ambiguity / unsupported feature (including client/bidirectional-streaming gRPC, `--transport curl` on gRPC, or gRPC built out) / non-TTY `tui` (zero outbound requests), `3` transport/TLS/reflection/timeout/incomplete transfer/protocol anomaly, `4` HTTP 4xx/5xx or non-OK gRPC with `--fail-on-http-error` (or failed chained prerequisite), `5` output write error, `6` `# @assert` failure (response output is still written first), `130` cancelled (`Ctrl-C` / `SIGTERM`).

---

## Unary & Server-Streaming gRPC Support (Beta)

Nuntio supports **unary and server-streaming gRPC requests** directly inside `.http` and `.rest` files alongside HTTP requests, sharing the same environment layering, `# @prompt`/`# @secret`, `< ./file.json` body includes, `# @assert` engine, cross-protocol chaining, and SQLite history — with zero `grpcurl` or system `protoc` dependencies.

### Syntax Cheatsheet

```http
@grpc_host = localhost:50051

### Say hello
# @name hello
# @assert status == OK
# @assert status == 0
# @assert header x-shared-meta == from-trailer
# @assert header x-trace-bin == AQID
# @assert body $.message == "Hello, Ada!"

GRPC {{grpc_host}}/nuntio.test.v1.EchoService/SayHello
authorization: Bearer {{token}}
x-request-id: req-1
x-tag: alpha
x-tag: beta
x-payload-bin: aGVsbG8=

{
  "name": "Ada"
}
```

### Targets and TLS

| Target Form | Transport | Default Port |
| --- | --- | --- |
| `localhost:50051/pkg.Service/Method` | Plaintext HTTP/2 | Explicit port required |
| `[::1]:50051/pkg.Service/Method` | Plaintext HTTP/2 (IPv6) | Explicit port required |
| `grpc://localhost/pkg.Service/Method` | Plaintext HTTP/2 | `80` |
| `grpcs://api.example.com/pkg.Service/Method` | TLS over HTTP/2 | `443` |

- Services without a package (e.g. `localhost:50051/Greeter/SayHello`) and template expressions (e.g. `GRPC {{endpoint}}/{{service}}/{{method}}`) are supported.
- Target validation runs in two phases: document syntax allows unresolved `{{...}}` variables, then resolved targets are strictly validated before opening any connection (rejecting missing service/method, unsupported schemes, embedded URL credentials, `?query`, `#fragment`, trailing `/`, and HTTP version suffixes).
- TLS (`grpcs://`) uses Rustls with native root certificates and never silently downgrades to plaintext or skips certificate verification.

### Schema Discovery: Server Reflection and Local `.proto` / Protoset Files

Nuntio supports two ways to discover protobuf service and message schemas (with zero `protoc` dependency):

1. **Server Reflection (default)** — when no local schema is configured, Nuntio discovers descriptors dynamically via `grpc.reflection.v1` (falling back to `grpc.reflection.v1alpha` strictly on `UNIMPLEMENTED`, never on authentication, TLS, connection, or deadline errors). Transitive imports are resolved recursively and cached in memory per `(authority, security, auth-context)` without storing raw credentials in cache keys or persisting descriptors to disk.
2. **Local `.proto` and binary protoset files** — for servers that disable reflection, declare local schema directives on a `GRPC` request or in `### Shared` (or pass `--proto` / `--proto-import` / `--protoset` to `nuntio run`):

```http
### Say hello (reflection-disabled server)
# @name hello_local
# @proto ./proto/echo.proto
# @proto-import ./proto
# @protoset ./proto/extra_types.pb
# @assert status == OK
GRPC {{grpc_host}}/nuntio.test.v1.EchoService/SayHello

{
  "name": "Ada"
}
```

- Paths in `# @proto`, `# @proto-import`, and `# @protoset` are repeatable, support `{{var}}` interpolation, and resolve relative to the `.http` file directory.
- `.proto` files are compiled in pure Rust using `protox` (built-in Google well-known types included; no external `protoc` binary required), cached in memory with automatic file stat invalidation, and validated before opening any network connection.
- When any local `# @proto` / `# @protoset` (or `--proto` / `--protoset`) is configured, Nuntio uses the local schema exclusively and does not silently fall back to server reflection.
- In mixed HTTP + gRPC documents, `# @proto` / `# @proto-import` / `# @protoset` in `### Shared` apply to gRPC blocks and are ignored by HTTP blocks (while declaring them directly on an HTTP block is rejected).
- If neither local schemas nor server reflection are available, execution fails cleanly with: `gRPC server reflection is unavailable; enable reflection on the server or configure a local schema with # @proto or # @protoset.`

### Metadata and Canonical Protobuf JSON Bodies

- Header lines under a `GRPC` request represent **gRPC metadata**: lowercase ASCII keys, repeated keys preserved, case-insensitive lookup, and `-bin` binary metadata represented in canonical standard base64.
- Transport-managed keys (`content-type`, `te`, `grpc-*`, `host`, `:pseudo-headers`) cannot be overridden.
- The request body is a single protobuf message in **canonical protobuf JSON mapping** (inline JSON or `< ./fixtures/user.json`; absent/empty body defaults to `{}`). Unknown fields and incompatible types are rejected rather than silently discarded.
- Supports 64-bit integer strings, enum names, base64 `bytes`, nested messages, repeated fields, maps, oneofs, and well-known types (`Timestamp`, `Duration`, `Empty`, and `google.protobuf.Any` when the embedded `@type` descriptor is discoverable via reflection).

### Assertions and Cross-Protocol Chaining

- **Status assertions**: canonical names on `==`/`!=` (`status == OK`, `status != NOT_FOUND`) and numeric codes `0..=16` on equality and ordering (`status == 5`, `status >= 5`). Ordering comparisons against symbolic names (e.g. `status >= OK`) are rejected.
- **Metadata assertions**: `header <key>` searches initial metadata followed by trailers (trailers take precedence, case-insensitive last-value-wins, canonical base64 for `-bin`).
- **Body assertions**: JSONPath evaluates against the canonical JSON response body. Unary non-OK responses have an empty body (`body $.field !exists` passes). Server-streaming RPCs emit one canonical JSON message per line (NDJSON); when 2+ messages are received, JSONPath assertions and chaining address them as a zero-indexed array (`body $[0].message == "Hello #1, Ada!"`, `{{stream.response.body.$[1].message}}`), and any messages delivered before a terminal non-OK trailer status are preserved alongside the terminal status and trailers.
- **Server-streaming output formats**:
  - `--output body`: streams newline-delimited canonical JSON (NDJSON) incrementally as each gRPC message arrives.
  - `--output json`: schema v2 adds `"streaming": true` and a decoded `"messages": [...]` array while preserving raw NDJSON in `response.body`.
  - `--output jsonl` / stdio v2: `headers` emits `"streaming": true`, each message flushes immediately as a `chunk` record, and `end` reports `"messages": N`, terminal `grpc_status`, `grpc_message`, and `trailers`. Unary gRPC v2 and HTTP v1 outputs remain unchanged.
- **Cross-protocol chaining**: HTTP → gRPC, gRPC → HTTP, and gRPC → gRPC all work via `{{req.response.body.$.path}}`, `{{req.response.headers.key}}`, `{{req.response.status}}`, `# @env-json-key`, and `# @env-header-key`. Unasserted gRPC prerequisites require `OK (0)`; prerequisites with explicit `# @assert` directives follow their assertions.

### Running gRPC from CLI and Neovim

```bash
# 1. Start the local deterministic example server (pure Rust via protox; no protoc needed)
cargo run --manifest-path cli/Cargo.toml --example grpc_test_server -- --port 50051

# 2. Inspect binary capabilities (zero network/config/history I/O)
nuntio capabilities --json

# 3. List and execute examples/grpc.http
nuntio list examples/grpc.http
nuntio run examples/grpc.http hello
nuntio run examples/grpc.http echo_metadata --output json
nuntio run examples/grpc.http expected_not_found --output jsonl
nuntio run examples/grpc.http server_stream
nuntio run examples/grpc.http server_stream --output json

# 4. Introspect gRPC services/methods/messages (reflection or local .proto/protoset)
nuntio grpc introspect localhost:50051 --json
nuntio grpc introspect --proto ./cli/tests/fixtures/grpc/echo.proto --proto-import ./cli/tests/fixtures/grpc --json
```

In Neovim, gRPC requires `transport = "native"` and the `nuntio` binary (Nuntio never silently switches away from `curl` or calls `grpcurl`):

```lua
require("nuntio").setup({
  transport = "native",
  native_path = "nuntio", -- or absolute path to built binary
  grpc = {
    lsp_reflection = {
      enabled = true,
      trust_localhost = true,       -- auto-reflect localhost / 127.0.0.1 / [::1] in background
      auto_reflect_remote = false,  -- require explicit `:Nuntio grpc trust` for remote endpoints
      ttl_ms = 60000,
    },
  },
})
```

**Reflection & local-schema LSP completion**: Inside `GRPC` blocks, Nuntio's in-process LSP completes service names, method names (unary sorted first, streaming labeled), protobuf JSON body fields (including nested messages, canonical `json_name` camelCase, 64-bit string placeholders, and well-known types), enum values, and target hover signatures asynchronously via `nuntio grpc introspect --stdio` (auth metadata is sent over stdin, never `argv`). Local `# @proto` / `# @protoset` schemas introspect offline with automatic file-stat invalidation. Use `:Nuntio grpc introspect`, `:Nuntio grpc trust`, `:Nuntio grpc status`, or `:Nuntio grpc clear` to manage schemas and remote endpoint trust explicitly.

Run `:checkhealth nuntio` to verify native binary availability, `capabilities --json`, compiled gRPC support, stdio v2 support, and configured Neovim transport.

### Error Semantics, Privacy, and Current Limitations

- **Completed responses vs. transport errors**: Server-returned non-OK statuses (`NOT_FOUND`, `PERMISSION_DENIED`, `UNAVAILABLE`, server `CANCELLED`, server `DEADLINE_EXCEEDED`) are completed responses (`exit 0`, or `exit 4` with `--fail-on-http-error`). Connection failures, TLS failures, reflection failures, protocol anomalies, and local deadline expiration are transport errors (`exit 3`); local `Ctrl-C`/`SIGTERM` cancellation exits `130`.
- **Privacy**: Sensitive metadata (`authorization`, cookies, tokens, API keys, `# @secret` values, and `-bin` encoded/decoded secrets) is scrubbed from diagnostics, error reports, assertion failures, public structured metadata output, sanitized `grpc-message` strings, and persisted SQLite history. Explicitly requested raw `--output body` and private stdio execution responses carry raw application response data as documented so API inspection and in-memory chaining remain accurate.
- **Current limitations (Beta)**:
  - Unary and server-streaming RPCs are supported (client-streaming and bidirectional-streaming methods are rejected with exit code `2`).
  - Not supported in `--transport curl`, Neovim `transport = "curl"`, `:Nuntio curl` / TUI `C` (copy as cURL), or `nuntio load` / `:Nuntio load` / TUI `L`.
  - Mutual TLS / client certificates, gRPC-Web, and custom compression settings are deferred.

---

### Standalone Engine vs Neovim Capabilities

Unsupported directives remain discoverable and inspectable in the TUI with exact `file:line` diagnostics and are blocked before opening any network connection — never silently stripped:

| Capability | `nuntio.nvim` (`curl`) | `nuntio.nvim` (`native`) | Standalone CLI / TUI (`native`) | Standalone CLI / TUI (`--transport curl`) |
| --- | --- | --- | --- | --- |
| `.http`/`.rest` parsing, `### Shared`, `.env*`, `http-client*.env.json`, dynamic `$vars` | Yes | Yes | Yes | Yes |
| `# @assert` assertions (`status`, `header`, JSONPath `body`, `duration`, `### Shared`) | Yes | Yes | Yes (exit `6` in CLI, `Tests` tab in TUI) | Yes |
| Request chaining (`{{req.response...}}`, `{{req.request...}}`) & `# @env-json-key` / `# @env-header-key` | Yes | Yes | Yes (auto-ordered in CLI; explicit confirm in TUI) | Yes |
| Unary & server-streaming gRPC (`GRPC` via reflection or local `.proto`/protoset, live NDJSON, metadata/trailers) *(Beta)* | Rejected pre-send | Yes (stdio v2) | Yes (CLI `nuntio run` & TUI `nuntio tui`) | Rejected pre-send |
| Body file includes (`<` / `<@`), response exports (`>>` / `>>!`), simplified `multipart/form-data`, `# @prompt` / `# @secret`, `# @jq` | Yes | Yes | Yes | Yes |
| Live SSE streaming & cancellation | Yes | Yes | Yes (incl. structured SSE viewer) | Yes |
| `# @cookie-jar` / `# @no-cookie-jar` persistent Netscape cookie jar | Yes | Yes | Yes (incl. TUI Cookie Inspector `J`) | Yes |
| `# @curl-*`, HTTP/3 | Yes | Rejected pre-send | Rejected pre-send | Yes (reserved output flags blocked) |
| Load testing (`# @load`, `# @data`, `# @scenario`, `# @steps`, `# @think`, `# @load-mix`) | Yes (HTTP) | Yes (HTTP, Lua-side) | Yes (HTTP; gRPC rejected pre-send) | Yes (HTTP) |
| OpenAPI 3.x / Swagger 2.0 browsing & `.http` generation | Yes (LSP + picker) | Yes (LSP + picker) | Yes (`nuntio openapi` & TUI `O` Explorer) | Yes |

### Architecture Decision Records

Key design decisions for the standalone application are documented under [docs/adr/](docs/adr/):

- [ADR 0001 — Configuration and State Ownership](docs/adr/0001-configuration-and-state-ownership.md)
- [ADR 0002 — Persistent History Schema and Privacy Defaults](docs/adr/0002-persistent-history-schema-and-privacy.md)
- [ADR 0003 — Project and Request Identity](docs/adr/0003-project-and-request-identity.md)
- [ADR 0004 — TUI Event Model and Terminal Lifecycle](docs/adr/0004-tui-event-and-terminal-lifecycle.md)
- [ADR 0005 — Execution Lifecycle and Concurrency](docs/adr/0005-execution-lifecycle-and-concurrency.md)
- [ADR 0006 — Environment Scope, Provenance, and Protection](docs/adr/0006-environment-scope-and-protection.md)
- [ADR 0007 — First-Class Unary gRPC Requests (Beta)](docs/adr/0007-grpc-unary-requests.md)
- [ADR 0008 — First-Class Server-Streaming gRPC (Beta)](docs/adr/0008-grpc-server-streaming.md)
- [ADR 0009 — Standalone Personal Workspaces and Lossless Source Editing](docs/adr/0009-standalone-workspaces-and-lossless-source-editing.md)
- [ADR 0010 — TUI 2.0 Workbench Shell, Action Registry, Glyphs, and Cookie Isolation](docs/adr/0010-tui-workbench-architecture-and-cookie-isolation.md)

### Choosing `curl` vs `native` in Neovim

- **`curl` (default in Neovim)**: Zero extra installation; supports `# @curl-*`, persistent cookie jars, simplified multipart, HTTP/3, and `:Nuntio load`.
- **`native` (opt-in in Neovim)**: Uses `nuntio transport --stdio` for the exact same Reqwest HTTP/TLS/SSE engine as `nuntio run` and CI while preserving Neovim's unsaved buffers, variable resolution, assertions, chaining, and response UI.

```lua
require("nuntio").setup({
  transport = "native",     -- "curl" (default) or "native"
  native_path = "nuntio",   -- executable name on $PATH or explicit binary path
})
```

Run `:checkhealth nuntio` to inspect the active transport and available binaries. Incompatible `# @curl-*` directives fail before sending under `native` and identify the curl option — Nuntio never silently falls back between transports.

---

## Testing

Run the automated test suites locally:

```bash
# Rust CLI & TUI formatting, lints, unit/integration tests, default and HTTP-only builds
cargo fmt --manifest-path cli/Cargo.toml -- --check
cargo clippy --manifest-path cli/Cargo.toml --all-targets --locked -- -D warnings
cargo test --manifest-path cli/Cargo.toml --locked
cargo build --manifest-path cli/Cargo.toml --release --locked
cargo build --manifest-path cli/Cargo.toml --no-default-features --locked
cargo build --manifest-path cli/Cargo.toml --example grpc_test_server --locked

# Neovim test suite (pass NUNTIO_NATIVE_BIN and NUNTIO_GRPC_TEST_SERVER for live native HTTP + gRPC tests)
NUNTIO_NATIVE_BIN="$PWD/cli/target/release/nuntio" \
NUNTIO_GRPC_TEST_SERVER="$PWD/cli/target/debug/examples/grpc_test_server" \
  nvim --clean -u NONE -l tests/run_tests.lua
```

---

## License

MIT License. Copyright (c) 2026 Erick Amorim.
