local M = {}

---@class NuntioUIResponseConfig
---@field layout? "split"|"float"
---@field position? "right"|"below"|"left"|"above"
---@field width? number Fraction (0-1) or column count
---@field height? number Fraction (0-1) or line count
---@field auto_open? boolean Automatically show response window when a request finishes
---@field focus_on_open? boolean Move cursor to response window on :Nuntio open/toggle/last/response
---@field focus_on_run? boolean Move cursor to response window when a request finishes
---@field remember_view? boolean Preserve active view across responses and reopenings
---@field default_view? "body"|"headers"|"all"|"headers_body"|"stats"|"raw"|"verbose"|"chain"|"tests"
---@field max_size? number Max bytes to display before truncating
---@field show_header? boolean Show restrained request identity header above content

---@class NuntioUIWinbarConfig
---@field enabled? boolean
---@field responsive? boolean
---@field show_request_name? boolean
---@field show_status? boolean
---@field show_duration? boolean
---@field show_size? boolean
---@field show_env? boolean
---@field show_history_position? boolean
---@field compact? boolean

---@class NuntioUIDocumentConfig
---@field separators? boolean Draw horizontal divider rules on ### boundaries
---@field run_hint? false|"none"|"active"|"all" When to show subtle run hints on requests
---@field execution_status? boolean Show inline execution status (e.g. 200 · 42ms) on request headers
---@field highlight_active_request? boolean Subtly highlight active/displayed request boundaries

---@class NuntioUIKeymapsConfig
---@field enabled? boolean
---@field close? string|false
---@field help? string|false
---@field next_view? string|false
---@field prev_view? string|false
---@field select_view? string|false
---@field next_history? string|false
---@field prev_history? string|false
---@field filter? string|false
---@field filter_clear? string|false
---@field history? string|false
---@field diff? string|false
---@field copy_body? string|false
---@field copy_headers? string|false
---@field copy_curl? string|false
---@field copy_jsonpath? string|false
---@field json_explore? string|false
---@field generate_tests? string|false
---@field replay? string|false

---@class NuntioUIConfig
---@field preset? "minimal"|"compact"|"detailed"
---@field icons? boolean|"minimal"|"emoji"|"nerd"
---@field response? NuntioUIResponseConfig
---@field winbar? NuntioUIWinbarConfig|boolean
---@field document? NuntioUIDocumentConfig
---@field keymaps? NuntioUIKeymapsConfig
---@field picker? "auto"|"telescope"|"snacks"|"fzf_lua"|"builtin"|"ui_select"
---@field find_scope? "buffer"|"workspace"
--- Legacy/deprecated aliases (kept for backward compatibility)
---@field display_mode? "split"|"float"
---@field split_direction? "right"|"below"|"left"|"above"
---@field width? number
---@field height? number
---@field default_view? string
---@field max_response_size? number

---@class NuntioLspConfig
---@field enable? boolean
---@field diagnostics? boolean
---@field completion? boolean
---@field hover? boolean
---@field document_symbols? boolean

---@class NuntioLoadConfig
---@field defaults? { requests?: integer, concurrency?: integer }
---@field curl? { max_concurrency?: integer, max_requests?: integer, max_duration?: integer }
---@field client_bound_threshold? number

---@class NuntioOpenApiConfig
---@field auto_discover? boolean Automatically discover openapi.{json,yaml,yml} / swagger.{json,yaml,yml} in workspace
---@field spec? string|string[] Explicit OpenAPI file path(s) or HTTP(S) URL(s)
---@field sources? table<string, NuntioOpenApiSourceConfig> Per-URL or per-origin OpenAPI auth & transport settings
---@field base_url_var? string Variable name used in generated requests (e.g. "BASE" -> {{BASE}})
---@field diagnostics? boolean Enable schema-aware OpenAPI LSP diagnostics when a spec is active
---@field allow_insecure_http? boolean Allow sending OpenAPI spec auth over plain http:// (default false; local dev only)
---@field auto_fetch_remote? boolean Automatically fetch untrusted `# @openapi https://...` directives in background (default false)
---@field trust_localhost? boolean Trust localhost/127.0.0.1 remote OpenAPI directives automatically (default true)

---@class NuntioValidationConfig
---@field enabled? boolean Enable live semantic request diagnostics only
---@field duplicate_names? boolean Diagnose duplicate explicit request names
---@field ambiguous_references? boolean Diagnose undefined or ambiguous request references
---@field headers? boolean Diagnose repeated singleton headers and JSON bodies without Content-Type
---@field debounce_ms? integer

---@class NuntioFilterCompletionConfig
---@field enabled? boolean
---@field auto_trigger? boolean
---@field max_items? integer
---@field max_array_samples? integer
---@field max_response_bytes? integer
---@field show_types? boolean
---@field show_value_previews? boolean
---@field mask_sensitive_values? boolean
---@field preview_max_length? integer

---@class NuntioFilterConfig
---@field completion? NuntioFilterCompletionConfig
---@field live_preview? { debounce_ms?: integer }

---@class NuntioGrpcLspReflectionConfig
---@field enabled? boolean Enable reflection/local-schema gRPC LSP completion (default true)
---@field trust_localhost? boolean Automatically reflect localhost/127.0.0.1/[::1] endpoints in background (default true)
---@field auto_reflect_remote? boolean Automatically reflect non-localhost remote endpoints in background without explicit trust (default false)
---@field ttl_ms? integer In-memory reflection schema cache TTL in milliseconds (default 60000)
---@field timeout_ms? integer Per-introspection deadline in milliseconds (default 5000)

---@class NuntioGrpcConfig
---@field lsp_reflection? NuntioGrpcLspReflectionConfig

---@class NuntioConfig
---@field default_env? string
---@field environment_scope? "b"|"g"
---@field transport? "curl"|"native"
---@field native_path? string
---@field curl_path? string
---@field timeout? number Request timeout in milliseconds
---@field additional_curl_args? string[]
---@field auto_run_dependencies? boolean
---@field inlay_icons? boolean Deprecated alias for ui.document.execution_status
---@field icons? { loading: string, done: string, error: string }
---@field dividers? { enabled?: boolean, icon?: string, shared_icon?: string, hint?: boolean, style?: "above" | "eol" | "both" } Deprecated alias for ui.document
---@field lsp? NuntioLspConfig
---@field ui? NuntioUIConfig
---@field load? NuntioLoadConfig
---@field openapi? NuntioOpenApiConfig
---@field validation? NuntioValidationConfig
---@field filter? NuntioFilterConfig

local VALID_VIEWS = {
  body = "body",
  headers = "headers",
  all = "headers_body",
  headers_body = "headers_body",
  stats = "stats",
  raw = "verbose",
  verbose = "verbose",
  chain = "chain",
  tests = "tests",
}

local VALID_LAYOUTS = { split = true, float = true }
local VALID_POSITIONS = { right = true, below = true, left = true, above = true }
local VALID_PICKERS = { auto = true, telescope = true, snacks = true, fzf_lua = true, builtin = true, ui_select = true }
local VALID_SCOPES = { buffer = true, workspace = true }
local VALID_RUN_HINTS = { none = true, active = true, all = true }
local VALID_ICON_MODES = { minimal = true, emoji = true, nerd = true }
local VALID_TRANSPORTS = { curl = true, native = true }

--- Appearance presets affect presentation only, never HTTP execution semantics.
M.presets = {
  minimal = {
    ui = {
      preset = "minimal",
      response = {
        width = 0.45,
        height = 0.45,
        show_header = true,
      },
      winbar = {
        enabled = true,
        responsive = true,
        show_request_name = true,
        show_status = true,
        show_duration = true,
        show_size = true,
        show_env = false,
        show_history_position = false,
        compact = false,
      },
      document = {
        separators = false,
        run_hint = "active",
        execution_status = true,
        highlight_active_request = true,
      },
    },
  },
  compact = {
    ui = {
      preset = "compact",
      response = {
        width = 0.40,
        height = 0.40,
        show_header = false,
      },
      winbar = {
        enabled = true,
        responsive = true,
        show_request_name = false,
        show_status = true,
        show_duration = true,
        show_size = false,
        show_env = false,
        show_history_position = false,
        compact = true,
      },
      document = {
        separators = false,
        run_hint = "none",
        execution_status = true,
        highlight_active_request = false,
      },
    },
  },
  detailed = {
    ui = {
      preset = "detailed",
      response = {
        width = 0.48,
        height = 0.50,
        show_header = true,
      },
      winbar = {
        enabled = true,
        responsive = true,
        show_request_name = true,
        show_status = true,
        show_duration = true,
        show_size = true,
        show_env = true,
        show_history_position = true,
        compact = false,
      },
      document = {
        separators = true,
        run_hint = "active",
        execution_status = true,
        highlight_active_request = true,
      },
    },
  },
}

---@type NuntioConfig
M.defaults = {
  default_env = "dev",
  environment_scope = "b",
  auto_run_dependencies = true,
  transport = "curl",
  native_path = "nuntio",
  curl_path = "curl",
  timeout = 60000,
  additional_curl_args = {},
  inlay_icons = true,
  icons = {
    loading = "…",
    done = "✔",
    error = "✘",
  },
  dividers = {
    enabled = false,
    icon = "",
    shared_icon = "",
    hint = false,
    style = "above",
  },
  lsp = {
    enable = true,
    diagnostics = true,
    completion = true,
    hover = true,
    document_symbols = true,
  },
  grpc = {
    lsp_reflection = {
      enabled = true,
      trust_localhost = true,
      auto_reflect_remote = false,
      ttl_ms = 60000,
      timeout_ms = 5000,
    },
  },
  ui = {
    preset = "minimal",
    icons = true,
    response = {
      layout = "split",
      position = "right",
      width = 0.45,
      height = 0.45,
      auto_open = true,
      focus_on_open = false,
      focus_on_run = false,
      remember_view = true,
      default_view = "body",
      max_size = 1048576, -- 1 MB
      show_header = true,
    },
    winbar = {
      enabled = true,
      responsive = true,
      show_request_name = true,
      show_status = true,
      show_duration = true,
      show_size = true,
      show_env = false,
      show_history_position = false,
      compact = false,
    },
    document = {
      separators = false,
      run_hint = "active",
      execution_status = true,
      highlight_active_request = true,
    },
    keymaps = {
      enabled = true,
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
      copy_jsonpath = "gp",
      json_explore = "gJ",
      generate_tests = "gA",
      replay = "gR",
    },
    picker = "auto",
    find_scope = "buffer",
    -- Legacy mirrors kept in sync automatically
    display_mode = "split",
    split_direction = "right",
    width = 0.45,
    height = 0.45,
    default_view = "body",
    max_response_size = 1048576,
  },
  load = {
    defaults = {
      requests = 100,
      concurrency = 10,
    },
    curl = {
      max_concurrency = 50,
      max_requests = 5000,
      max_duration = 300,
    },
    client_bound_threshold = 0.3,
  },
  openapi = {
    auto_discover = true,
    spec = nil,
    sources = {},
    base_url_var = "BASE",
    diagnostics = true,
    allow_insecure_http = false,
    auto_fetch_remote = false,
    trust_localhost = true,
  },
  validation = {
    enabled = true,
    duplicate_names = true,
    ambiguous_references = true,
    headers = true,
    debounce_ms = 180,
  },
  filter = {
    completion = {
      enabled = true,
      auto_trigger = true,
      max_items = 50,
      max_array_samples = 100,
      max_response_bytes = 262144,
      show_types = true,
      show_value_previews = true,
      mask_sensitive_values = true,
      preview_max_length = 48,
    },
    live_preview = { debounce_ms = 100 },
  },
}

--- Track deprecation warnings already shown so setup() is never noisy across reloads
M._deprecations = {}
local warned_deprecations = {}

local function record_deprecation(old_key, new_key)
  M._deprecations[old_key] = new_key
  if not warned_deprecations[old_key] then
    warned_deprecations[old_key] = true
  end
end

--- Normalize a view name or alias (e.g. "all" -> "headers_body", "raw" -> "verbose")
---@param name? string
---@return string|nil
function M.normalize_view(name)
  if type(name) ~= "string" then return nil end
  return VALID_VIEWS[name:lower()]
end

--- Build legacy-migrated overlay from user options without mutating caller table.
--- Explicit canonical options always take precedence over legacy aliases.
---@param user_opts table
---@return table normalized
local function normalize_user_opts(user_opts)
  local norm = vim.deepcopy(user_opts)
  norm.ui = type(norm.ui) == "table" and norm.ui or {}
  norm.ui.response = type(norm.ui.response) == "table" and norm.ui.response or {}
  norm.ui.document = type(norm.ui.document) == "table" and norm.ui.document or {}

  -- Handle legacy boolean `ui.winbar = true|false`
  if type(norm.ui.winbar) == "boolean" then
    record_deprecation("ui.winbar (boolean)", "ui.winbar.enabled")
    norm.ui.winbar = { enabled = norm.ui.winbar }
  elseif norm.ui.winbar ~= nil and type(norm.ui.winbar) ~= "table" then
    vim.notify("Nuntio: invalid ui.winbar option; expected table or boolean", vim.log.levels.WARN)
    norm.ui.winbar = {}
  end

  -- Map legacy ui.* fields to ui.response.* only when canonical field wasn't set
  local resp = norm.ui.response
  if norm.ui.display_mode ~= nil then
    record_deprecation("ui.display_mode", "ui.response.layout")
    if resp.layout == nil then resp.layout = norm.ui.display_mode end
  end
  if norm.ui.split_direction ~= nil then
    record_deprecation("ui.split_direction", "ui.response.position")
    if resp.position == nil then resp.position = norm.ui.split_direction end
  end
  if norm.ui.width ~= nil then
    record_deprecation("ui.width", "ui.response.width")
    if resp.width == nil then resp.width = norm.ui.width end
  end
  if norm.ui.height ~= nil then
    record_deprecation("ui.height", "ui.response.height")
    if resp.height == nil then resp.height = norm.ui.height end
  end
  if norm.ui.default_view ~= nil then
    record_deprecation("ui.default_view", "ui.response.default_view")
    if resp.default_view == nil then resp.default_view = norm.ui.default_view end
  end
  if norm.ui.max_response_size ~= nil then
    record_deprecation("ui.max_response_size", "ui.response.max_size")
    if resp.max_size == nil then resp.max_size = norm.ui.max_response_size end
  end

  -- Map legacy top-level inlay_icons -> ui.document.execution_status
  if norm.inlay_icons ~= nil then
    record_deprecation("inlay_icons", "ui.document.execution_status")
    if norm.ui.document.execution_status == nil then
      norm.ui.document.execution_status = norm.inlay_icons
    end
  end

  -- Map legacy top-level dividers -> ui.document
  if type(norm.dividers) == "table" then
    record_deprecation("dividers", "ui.document")
    if norm.dividers.enabled ~= nil and norm.ui.document.separators == nil then
      norm.ui.document.separators = norm.dividers.enabled
    end
    if norm.dividers.hint ~= nil and norm.ui.document.run_hint == nil then
      norm.ui.document.run_hint = norm.dividers.hint and "all" or "none"
    end
    -- Preserve legacy divider icon/style for explicit opt-in users
    norm.dividers._explicit = true
  end

  return norm
end

--- Validate resolved config values and clamp/fallback invalid ones cleanly.
---@param cfg NuntioConfig
local function validate_and_sync(cfg)
  local ui = cfg.ui
  local resp = ui.response
  local doc = ui.document

  if not VALID_TRANSPORTS[cfg.transport] then
    vim.notify(string.format("Nuntio: invalid transport '%s'; falling back to 'curl'", tostring(cfg.transport)), vim.log.levels.WARN)
    cfg.transport = "curl"
  end

  if cfg.native_path == nil or cfg.native_path == "" then
    cfg.native_path = "nuntio"
  end

  if not VALID_LAYOUTS[resp.layout] then
    vim.notify(string.format("Nuntio: invalid ui.response.layout '%s'; falling back to 'split'", tostring(resp.layout)), vim.log.levels.WARN)
    resp.layout = "split"
  end

  if not VALID_POSITIONS[resp.position] then
    vim.notify(string.format("Nuntio: invalid ui.response.position '%s'; falling back to 'right'", tostring(resp.position)), vim.log.levels.WARN)
    resp.position = "right"
  end

  if type(resp.width) ~= "number" or resp.width <= 0 then
    vim.notify("Nuntio: invalid ui.response.width; falling back to 0.45", vim.log.levels.WARN)
    resp.width = 0.45
  end

  if type(resp.height) ~= "number" or resp.height <= 0 then
    vim.notify("Nuntio: invalid ui.response.height; falling back to 0.45", vim.log.levels.WARN)
    resp.height = 0.45
  end

  if type(resp.max_size) ~= "number" or resp.max_size <= 0 then
    resp.max_size = 1048576
  end

  local norm_view = M.normalize_view(resp.default_view)
  if not norm_view then
    vim.notify(string.format("Nuntio: invalid ui.response.default_view '%s'; falling back to 'body'", tostring(resp.default_view)), vim.log.levels.WARN)
    resp.default_view = "body"
  else
    resp.default_view = norm_view
  end

  if doc.run_hint == false then
    doc.run_hint = "none"
  elseif doc.run_hint == true then
    doc.run_hint = "all"
  elseif not VALID_RUN_HINTS[doc.run_hint] then
    doc.run_hint = "active"
  end

  if type(ui.icons) ~= "boolean" and not VALID_ICON_MODES[ui.icons] then
    vim.notify(string.format("Nuntio: invalid ui.icons '%s'; expected boolean, 'minimal', 'emoji', or 'nerd'", tostring(ui.icons)), vim.log.levels.WARN)
    ui.icons = true
  end

  if not VALID_PICKERS[ui.picker] then
    ui.picker = "auto"
  end

  if not VALID_SCOPES[ui.find_scope] then
    ui.find_scope = "buffer"
  end

  -- Keep legacy mirror fields synchronized for external readers
  ui.display_mode = resp.layout
  ui.split_direction = resp.position
  ui.width = resp.width
  ui.height = resp.height
  ui.default_view = resp.default_view
  ui.max_response_size = resp.max_size
  cfg.inlay_icons = doc.execution_status
  cfg.dividers.enabled = doc.separators
end

---@type NuntioConfig
M.values = vim.deepcopy(M.defaults)
validate_and_sync(M.values)

--- Setup user options with deterministic precedence:
--- defaults < preset < legacy aliases < explicit canonical options.
---@param user_opts? NuntioConfig
function M.setup(user_opts)
  M._deprecations = {}
  local base = vim.deepcopy(M.defaults)

  if type(user_opts) ~= "table" then
    M.values = base
    validate_and_sync(M.values)
    return
  end

  -- Resolve preset first
  local preset_name = (type(user_opts.ui) == "table" and user_opts.ui.preset) or "minimal"
  local preset = M.presets[preset_name]
  if not preset then
    vim.notify(string.format("Nuntio: unknown ui.preset '%s'; falling back to 'minimal'", tostring(preset_name)), vim.log.levels.WARN)
    preset_name = "minimal"
    preset = M.presets.minimal
  end

  local merged = vim.tbl_deep_extend("force", base, vim.deepcopy(preset))
  local normalized = normalize_user_opts(user_opts)
  normalized.ui.preset = preset_name

  M.values = vim.tbl_deep_extend("force", merged, normalized)
  validate_and_sync(M.values)
end

--- Get current configuration
---@return NuntioConfig
function M.get()
  return M.values
end

--- Return deprecation mappings triggered by the last setup() call
---@return table<string, string>
function M.get_deprecations()
  return vim.deepcopy(M._deprecations)
end

return M
