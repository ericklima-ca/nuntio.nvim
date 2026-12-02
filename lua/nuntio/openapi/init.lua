local Config = require("nuntio.config")
local Spec = require("nuntio.openapi.spec")
local Utils = require("nuntio.utils")
local Yaml = require("nuntio.openapi.yaml")

local M = {}

--- Standard OpenAPI / Swagger filenames searched during workspace auto-discovery
M.CANDIDATE_FILES = {
  "openapi.json",
  "openapi.yaml",
  "openapi.yml",
  "swagger.json",
  "swagger.yaml",
  "swagger.yml",
  "docs/openapi.json",
  "docs/openapi.yaml",
  "docs/openapi.yml",
  "api/openapi.json",
  "api/openapi.yaml",
  "api/openapi.yml",
}

--- Cache for local files: abs_path -> { mtime: number, size: number, spec: NuntioOpenApiSpec }
---@type table<string, { mtime: number, size: number, spec: NuntioOpenApiSpec }>
local file_cache = {}

--- Cache for fetched remote URLs: url -> NuntioOpenApiSpec
---@type table<string, NuntioOpenApiSpec>
local url_cache = {}

--- Track in-flight remote URL fetches to prevent duplicate requests
---@type table<string, boolean>
local url_in_flight = {}

--- Manually loaded spec (via `:Nuntio openapi <path|url>`)
---@type NuntioOpenApiSpec|nil
M.manual_spec = nil
---@type string|nil
M.manual_source = nil

--- Check whether a string looks like an HTTP/HTTPS URL
---@param s? string
---@return boolean
function M.is_url(s)
  return type(s) == "string" and (s:match("^https?://") ~= nil)
end

--- Refresh LSP diagnostics on all loaded HTTP source buffers after a spec loads/reloads
local function refresh_open_diagnostics()
  local ok, Diagnostics = pcall(require, "nuntio.lsp.diagnostics")
  if not ok or not Diagnostics.check then return end
  for _, b in ipairs(vim.api.nvim_list_bufs()) do
    if vim.api.nvim_buf_is_loaded(b) and Utils.is_http_document(b) then
      pcall(Diagnostics.check, b)
    end
  end
end

--- Resolve a possibly relative path against `base_dir`
---@param path string
---@param base_dir? string
---@return string
function M.resolve_path(path, base_dir)
  path = Utils.trim(path or "")
  -- Expand ~
  if path:sub(1, 1) == "~" then
    path = vim.fn.expand(path)
  end
  if path:match("^/") or path:match("^%a:[/\\]") then
    return vim.fs.normalize(path)
  end
  local dir = (base_dir and base_dir ~= "") and base_dir or vim.uv.cwd()
  return vim.fs.normalize(vim.fs.joinpath(dir, path))
end

--- Load and parse a local OpenAPI JSON or YAML file (with mtime caching).
---@param path string
---@param base_dir? string
---@return NuntioOpenApiSpec|nil spec, string|nil err
function M.load_file(path, base_dir)
  local abs = M.resolve_path(path, base_dir)
  local stat = vim.uv.fs_stat(abs)
  if not stat or stat.type ~= "file" then
    return nil, "OpenAPI file not found: " .. path
  end

  local mtime = (stat.mtime and stat.mtime.sec) or 0
  local size = stat.size or 0
  local cached = file_cache[abs]
  if cached and cached.mtime == mtime and cached.size == size then
    return cached.spec, nil
  end

  local content = Utils.read_file(abs)
  if not content or content == "" then
    return nil, "OpenAPI file is empty: " .. path
  end

  local raw, dec_err = Yaml.decode(content)
  if not raw then
    return nil, dec_err or ("failed to decode OpenAPI spec: " .. path)
  end

  local spec, parse_err = Spec.parse(raw, abs)
  if not spec then
    return nil, parse_err or ("invalid OpenAPI specification: " .. path)
  end

  file_cache[abs] = { mtime = mtime, size = size, spec = spec }
  return spec, nil
end

--- Asynchronously fetch and parse a remote OpenAPI specification URL via system curl.
---@param url string
---@param on_done? fun(spec: NuntioOpenApiSpec|nil, err: string|nil)
---@param opts? { force?: boolean }
function M.load_url(url, on_done, opts)
  opts = opts or {}
  if not opts.force and url_cache[url] then
    if on_done then on_done(url_cache[url], nil) end
    return
  end
  if url_in_flight[url] then
    return
  end

  url_in_flight[url] = true
  local curl_bin = Config.get().curl_path or "curl"
  vim.system({ curl_bin, "-sS", "-L", "--max-time", "15", url }, { text = true }, function(res)
    vim.schedule(function()
      url_in_flight[url] = nil
      if res.code ~= 0 then
        local err = Utils.trim(res.stderr or "")
        if err == "" then
          err = string.format("curl exited with code %d fetching %s", res.code, url)
        end
        if on_done then on_done(nil, err) end
        return
      end

      local raw, dec_err = Yaml.decode(res.stdout or "")
      if not raw then
        if on_done then on_done(nil, dec_err or "failed to decode remote OpenAPI spec") end
        return
      end

      local spec, parse_err = Spec.parse(raw, url)
      if not spec then
        if on_done then on_done(nil, parse_err or "invalid remote OpenAPI specification") end
        return
      end

      url_cache[url] = spec
      if M.manual_source == url then
        M.manual_spec = spec
      end
      refresh_open_diagnostics()
      if on_done then on_done(spec, nil) end
    end)
  end)
end

--- Walk parent directories from `start_dir` up to workspace root/filesystem root looking for an OpenAPI spec.
---@param start_dir? string
---@return string|nil abs_path
function M.discover_in_dir(start_dir)
  local current = start_dir
  if not current or current == "" then
    current = vim.uv.cwd()
  end
  current = vim.fs.normalize(current)
  local cwd = vim.fs.normalize(vim.uv.cwd() or "")

  local depth = 0
  while current and current ~= "" and depth < 12 do
    for _, rel in ipairs(M.CANDIDATE_FILES) do
      local candidate = vim.fs.normalize(vim.fs.joinpath(current, rel))
      local st = vim.uv.fs_stat(candidate)
      if st and st.type == "file" then
        return candidate
      end
    end

    -- Stop at git root or cwd boundary to avoid walking outside the project
    if vim.uv.fs_stat(vim.fs.joinpath(current, ".git")) or current == cwd then
      break
    end
    local parent = vim.fs.dirname(current)
    if not parent or parent == current then
      break
    end
    current = parent
    depth = depth + 1
  end

  return nil
end

--- Extract `# @openapi <path|url>` directive from buffer lines, if present.
---@param lines string[]
---@return string|nil source, integer|nil lnum_0
function M.extract_directive(lines)
  for i, line in ipairs(lines or {}) do
    local target = line:match("^%s*#%s*@openapi%s+(.+)$")
    if target then
      local trimmed = Utils.trim(target)
      if trimmed ~= "" then
        return trimmed, i - 1
      end
    end
  end
  return nil, nil
end

--- Resolve the active OpenAPI specification for a buffer (non-blocking).
--- Priority: `# @openapi` directive -> manual `:Nuntio openapi` -> `opts.openapi.spec` -> auto-discovery.
---@param bufnr? integer
---@return NuntioOpenApiSpec|nil spec
---@return string|nil err_or_pending
function M.get_for_buffer(bufnr)
  bufnr = bufnr or vim.api.nvim_get_current_buf()
  local buf_dir = vim.uv.cwd()
  local lines = nil
  if bufnr and vim.api.nvim_buf_is_valid(bufnr) then
    local bname = vim.api.nvim_buf_get_name(bufnr)
    if bname ~= "" and not bname:match("^nuntio://") then
      buf_dir = vim.fs.dirname(vim.fs.normalize(vim.fn.fnamemodify(bname, ":p")))
    end
    if Utils.is_http_document(bufnr) then
      lines = vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
    end
  end

  -- 1. Buffer-local `# @openapi <path|url>` directive
  if lines then
    local dir_source = M.extract_directive(lines)
    if dir_source then
      if M.is_url(dir_source) then
        if url_cache[dir_source] then
          return url_cache[dir_source], nil
        end
        -- Kick off background fetch for LSP/subsequent calls
        M.load_url(dir_source)
        return nil, "fetching " .. dir_source
      end
      return M.load_file(dir_source, buf_dir)
    end
  end

  -- 2. Manually loaded spec (`:Nuntio openapi <path|url>`)
  if M.manual_spec then
    return M.manual_spec, nil
  end

  -- 3. Configured `opts.openapi.spec`
  local oa_cfg = Config.get().openapi or {}
  local cfg_specs = oa_cfg.spec
  if type(cfg_specs) == "string" and cfg_specs ~= "" then
    cfg_specs = { cfg_specs }
  end
  if type(cfg_specs) == "table" then
    for _, src in ipairs(cfg_specs) do
      if type(src) == "string" and src ~= "" then
        if M.is_url(src) then
          if url_cache[src] then
            return url_cache[src], nil
          end
          M.load_url(src)
        else
          local sp = M.load_file(src, buf_dir)
          if sp then return sp, nil end
        end
      end
    end
  end

  -- 4. Workspace auto-discovery
  if oa_cfg.auto_discover ~= false then
    local found = M.discover_in_dir(buf_dir)
    if found then
      return M.load_file(found, buf_dir)
    end
  end

  return nil, nil
end

--- Load a local file or remote URL as the active manual OpenAPI spec.
---@param source string File path or HTTP(S) URL
---@param on_done? fun(spec: NuntioOpenApiSpec|nil, err: string|nil)
---@param opts? { base_dir?: string, force?: boolean }
function M.load(source, on_done, opts)
  opts = opts or {}
  source = Utils.trim(source or "")
  if source == "" then
    if on_done then on_done(nil, "empty OpenAPI source") end
    return
  end

  if M.is_url(source) then
    M.manual_source = source
    M.load_url(source, function(spec, err)
      if spec then
        M.manual_spec = spec
      end
      if on_done then on_done(spec, err) end
    end, { force = opts.force })
    return
  end

  local spec, err = M.load_file(source, opts.base_dir)
  if spec then
    M.manual_source = spec.source
    M.manual_spec = spec
    refresh_open_diagnostics()
  end
  if on_done then on_done(spec, err) end
end

--- Reload cached specs for the current buffer/workspace.
---@param bufnr? integer
function M.reload(bufnr)
  file_cache = {}
  local manual_src = M.manual_source
  if manual_src then
    url_cache[manual_src] = nil
    M.manual_spec = nil
    M.load(manual_src, function(spec, err)
      if spec then
        vim.notify(string.format("Nuntio OpenAPI: reloaded %s (%d endpoints)", spec.title, #spec.endpoints), vim.log.levels.INFO)
      else
        vim.notify("Nuntio OpenAPI: reload failed — " .. tostring(err), vim.log.levels.ERROR)
      end
    end, { force = true })
    return
  end

  url_cache = {}
  local spec, err = M.get_for_buffer(bufnr)
  refresh_open_diagnostics()
  if spec then
    vim.notify(string.format("Nuntio OpenAPI: reloaded %s (%d endpoints)", spec.title, #spec.endpoints), vim.log.levels.INFO)
  elseif err then
    vim.notify("Nuntio OpenAPI: " .. tostring(err), vim.log.levels.INFO)
  else
    vim.notify("Nuntio OpenAPI: no active specification found to reload.", vim.log.levels.INFO)
  end
end

--- Clear manually loaded OpenAPI spec and all caches.
function M.clear()
  M.manual_spec = nil
  M.manual_source = nil
  file_cache = {}
  url_cache = {}
  url_in_flight = {}
  refresh_open_diagnostics()
end

--- Command handler for `:Nuntio openapi [path|url|reload|clear|status]`.
---@param arg? string
function M.command(arg)
  local sub = Utils.trim(arg or "")
  if sub == "" or sub == "status" then
    local spec, pending = M.get_for_buffer(0)
    if spec then
      local ver = spec.version ~= "" and (" v" .. spec.version) or ""
      vim.notify(string.format("Nuntio OpenAPI: %s%s · %d endpoints (%s)", spec.title, ver, #spec.endpoints, spec.source), vim.log.levels.INFO)
    elseif pending then
      vim.notify("Nuntio OpenAPI: " .. pending, vim.log.levels.INFO)
    else
      vim.notify("Nuntio OpenAPI: no active spec. Run `:Nuntio openapi <path|url>` or add `# @openapi <path|url>`.", vim.log.levels.INFO)
    end
    return
  end

  if sub == "reload" then
    M.reload(0)
    return
  end

  if sub == "clear" then
    M.clear()
    vim.notify("Nuntio OpenAPI: cleared loaded specification cache.", vim.log.levels.INFO)
    return
  end

  local bname = vim.api.nvim_buf_get_name(0)
  local base_dir = (bname ~= "" and not bname:match("^nuntio://")) and vim.fs.dirname(bname) or vim.uv.cwd()
  if M.is_url(sub) then
    vim.notify("Nuntio OpenAPI: fetching " .. sub .. "...", vim.log.levels.INFO)
  end
  M.load(sub, function(spec, err)
    if spec then
      local ver = spec.version ~= "" and (" v" .. spec.version) or ""
      vim.notify(string.format("Nuntio OpenAPI: loaded %s%s (%d endpoints)", spec.title, ver, #spec.endpoints), vim.log.levels.INFO)
    else
      vim.notify("Nuntio OpenAPI: " .. tostring(err or "failed to load specification"), vim.log.levels.ERROR)
    end
  end, { base_dir = base_dir, force = true })
end

return M
