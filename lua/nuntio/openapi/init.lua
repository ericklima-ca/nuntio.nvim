local Auth = require("nuntio.openapi.auth")
local Cache = require("nuntio.openapi.cache")
local Config = require("nuntio.config")
local Fetch = require("nuntio.openapi.fetch")
local Format = require("nuntio.ui.format")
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

--- Public mirrors of the currently active manually loaded spec (kept synced with Cache).
---@type NuntioOpenApiSpec|nil
M.manual_spec = nil
---@type string|nil
M.manual_source = nil

local function sync_manual_fields()
  M.manual_spec, M.manual_source = Cache.get_manual()
end

--- Prefix a message cleanly with `Nuntio OpenAPI:` without doubling `OpenAPI:`.
---@param msg any
---@return string
local function format_notice(msg)
  local s = tostring(msg or "")
  if s:match("^Nuntio%s") then
    return s
  end
  if s:match("^OpenAPI:") then
    return "Nuntio " .. s
  end
  return "Nuntio OpenAPI: " .. s
end

--- Check whether a string looks like an HTTP/HTTPS URL
---@param s? string
---@return boolean
function M.is_url(s)
  return type(s) == "string" and (s:match("^https?://") ~= nil)
end

--- Refresh LSP diagnostics on all loaded HTTP source buffers after a spec loads/reloads/fails.
local function refresh_open_diagnostics()
  local ok, Diagnostics = pcall(require, "nuntio.lsp.diagnostics")
  if not ok or not Diagnostics.check then return end
  for _, b in ipairs(vim.api.nvim_list_bufs()) do
    if vim.api.nvim_buf_is_loaded(b) and Utils.is_http_document(b) then
      pcall(Diagnostics.check, b)
    end
  end
end

--- Check whether a remote OpenAPI URL is trusted for background fetching (e.g. from `# @openapi`).
---@param url string
---@return boolean
function M.is_trusted(url)
  local parsed = Auth.parse_url(url)
  if not parsed then
    return false
  end
  if Cache.is_session_trusted(url) then
    return true
  end
  if Auth.is_configured_source(url) then
    return true
  end
  local oa_cfg = Config.get().openapi or {}
  if oa_cfg.auto_fetch_remote == true then
    return true
  end
  if oa_cfg.trust_localhost ~= false and Auth.is_localhost(parsed) then
    return true
  end
  return false
end

--- Explicitly trust a remote OpenAPI URL for the current Neovim session.
---@param url string
function M.trust_url(url)
  Cache.trust_url(url)
end

--- Return the cached fetch/auth error for a remote URL, if any.
---@param url string
---@return NuntioOpenApiFetchError|nil
function M.get_error_for_url(url)
  return Cache.get_url_error(url)
end

--- Return whether a remote URL currently has an in-flight request.
---@param url string
---@return boolean
function M.is_in_flight(url)
  return Cache.is_in_flight(url)
end

--- Resolve a possibly relative path against `base_dir`
---@param path string
---@param base_dir? string
---@return string
function M.resolve_path(path, base_dir)
  path = Utils.trim(path or "")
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
  local cached = Cache.get_file(abs, mtime, size)
  if cached then
    return cached, nil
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

  Cache.set_file(abs, mtime, size, spec)
  return spec, nil
end

--- Asynchronously fetch and parse a remote OpenAPI specification URL using hardened cURL transport.
--- Concurrent callers for the same URL share a single HTTP request and ALL receive the callback.
--- Failed fetches are cached until invalidated (`force = true`, `reload()`, `clear()`, or `auth`).
---@param url string
---@param on_done? fun(spec: NuntioOpenApiSpec|nil, err_msg: string|nil, err_obj?: NuntioOpenApiFetchError)
---@param opts? { force?: boolean, trust?: boolean, timeout_sec?: integer, max_redirects?: integer, curl_bin?: string }
function M.load_url(url, on_done, opts)
  opts = opts or {}

  local function invoke_cb(spec, err_obj)
    if type(on_done) == "function" then
      on_done(spec, err_obj and err_obj.message or nil, err_obj)
    end
  end

  local parsed, url_err = Auth.parse_url(url)
  if not parsed then
    local err_obj = {
      kind = "invalid_url",
      url = Format.sanitize_url(url),
      message = "OpenAPI: " .. tostring(url_err),
    }
    Cache.set_url_error(url, err_obj)
    invoke_cb(nil, err_obj)
    return
  end

  if opts.trust then
    Cache.trust_url(url)
  end

  if opts.force then
    Cache.invalidate_url(url)
  else
    local cached = Cache.get_url_spec(url)
    if cached then
      invoke_cb(cached, nil)
      return
    end
    local cached_err = Cache.get_url_error(url)
    if cached_err then
      invoke_cb(nil, cached_err)
      return
    end
    if Cache.join_in_flight(url, invoke_cb) then
      return
    end
  end

  -- Resolve URL-scoped OS env / session credentials strictly before spawning curl
  local resolved, auth_err = Auth.resolve_headers(url)
  if auth_err then
    Cache.set_url_error(url, auth_err)
    vim.schedule(refresh_open_diagnostics)
    invoke_cb(nil, auth_err)
    return
  end

  local ticket = Cache.start_in_flight(url, invoke_cb)
  local safe_url = Format.sanitize_url(url)

  local handle = Fetch.fetch(url, function(resp, fetch_err)
    if fetch_err then
      local committed = Cache.finish_in_flight(ticket.key, ticket.gen, ticket.req_id, nil, fetch_err)
      if committed then
        refresh_open_diagnostics()
      end
      return
    end

    local raw, dec_err = Yaml.decode(resp.body or "")
    if not raw then
      local parse_err = {
        kind = "parse",
        status = resp.status,
        url = safe_url,
        message = "OpenAPI: " .. tostring(dec_err or ("failed to decode remote spec from " .. safe_url)),
      }
      local committed = Cache.finish_in_flight(ticket.key, ticket.gen, ticket.req_id, nil, parse_err)
      if committed then
        refresh_open_diagnostics()
      end
      return
    end

    local spec, spec_err = Spec.parse(raw, safe_url)
    if not spec then
      local parse_err = {
        kind = "parse",
        status = resp.status,
        url = safe_url,
        message = "OpenAPI: " .. tostring(spec_err or ("invalid OpenAPI specification from " .. safe_url)),
      }
      local committed = Cache.finish_in_flight(ticket.key, ticket.gen, ticket.req_id, nil, parse_err)
      if committed then
        refresh_open_diagnostics()
      end
      return
    end

    local committed = Cache.finish_in_flight(ticket.key, ticket.gen, ticket.req_id, spec, nil)
    if committed then
      refresh_open_diagnostics()
    end
  end, {
    auth_headers = resolved.headers,
    has_auth = resolved.has_auth,
    timeout_sec = opts.timeout_sec,
    max_redirects = opts.max_redirects,
    curl_bin = opts.curl_bin,
  })

  Cache.attach_handle(ticket.key, ticket.req_id, handle)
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

--- Extract the remote OpenAPI URL associated with a buffer (directive -> manual source -> opts.openapi.spec).
---@param bufnr? integer
---@return string|nil
function M.find_buffer_url(bufnr)
  bufnr = bufnr or vim.api.nvim_get_current_buf()
  if bufnr and vim.api.nvim_buf_is_valid(bufnr) and Utils.is_http_document(bufnr) then
    local lines = vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
    local dir_source = M.extract_directive(lines)
    if dir_source and M.is_url(dir_source) then
      return dir_source
    end
  end

  local _, manual_source = Cache.get_manual()
  if manual_source and M.is_url(manual_source) then
    return manual_source
  end

  local oa_cfg = Config.get().openapi or {}
  local cfg_specs = oa_cfg.spec
  if type(cfg_specs) == "string" and M.is_url(cfg_specs) then
    return cfg_specs
  elseif type(cfg_specs) == "table" then
    for _, s in ipairs(cfg_specs) do
      if M.is_url(s) then
        return s
      end
    end
  end
  return nil
end

--- Passive, non-blocking resolution of the active OpenAPI specification for a buffer.
--- NEVER prompts interactively, NEVER re-fetches cached errors, and NEVER auto-fetches untrusted remote directives.
--- Priority: `# @openapi` directive -> manual `:Nuntio openapi` -> `opts.openapi.spec` -> auto-discovery.
---@param bufnr? integer
---@return NuntioOpenApiSpec|nil spec
---@return string|nil status_or_err_msg
---@return table|nil meta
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
        local cached = Cache.get_url_spec(dir_source)
        if cached then
          return cached, nil, nil
        end
        local cached_err = Cache.get_url_error(dir_source)
        if cached_err then
          return nil, cached_err.message, cached_err
        end
        local safe = Format.sanitize_url(dir_source)
        if Cache.is_in_flight(dir_source) then
          local msg = "fetching " .. safe
          return nil, msg, { kind = "fetching", url = safe, raw_url = dir_source, message = msg }
        end
        if not M.is_trusted(dir_source) then
          local msg = string.format(
            "OpenAPI: remote spec %s requires trust — run :Nuntio openapi trust or :Nuntio endpoints to fetch",
            safe
          )
          return nil, msg, { kind = "untrusted", url = safe, raw_url = dir_source, message = msg }
        end

        M.load_url(dir_source)
        local sync_err = Cache.get_url_error(dir_source)
        if sync_err then
          return nil, sync_err.message, sync_err
        end
        local msg = "fetching " .. safe
        return nil, msg, { kind = "fetching", url = safe, raw_url = dir_source, message = msg }
      end
      return M.load_file(dir_source, buf_dir)
    end
  end

  -- 2. Manually loaded spec (`:Nuntio openapi <path|url>`)
  local manual_spec, manual_source = Cache.get_manual()
  if manual_spec then
    return manual_spec, nil, nil
  end
  if manual_source and M.is_url(manual_source) then
    local cached_err = Cache.get_url_error(manual_source)
    if cached_err then
      return nil, cached_err.message, cached_err
    end
    if Cache.is_in_flight(manual_source) then
      local safe = Format.sanitize_url(manual_source)
      local msg = "fetching " .. safe
      return nil, msg, { kind = "fetching", url = safe, raw_url = manual_source, message = msg }
    end
  end

  -- 3. Configured `opts.openapi.spec`
  local oa_cfg = Config.get().openapi or {}
  local cfg_specs = oa_cfg.spec
  if type(cfg_specs) == "string" and cfg_specs ~= "" then
    cfg_specs = { cfg_specs }
  end
  local first_err = nil
  local first_pending = nil
  if type(cfg_specs) == "table" then
    for _, src in ipairs(cfg_specs) do
      if type(src) == "string" and src ~= "" then
        if M.is_url(src) then
          local cached = Cache.get_url_spec(src)
          if cached then
            return cached, nil, nil
          end
          local cached_err = Cache.get_url_error(src)
          if cached_err then
            first_err = first_err or cached_err
          else
            if not Cache.is_in_flight(src) then
              M.load_url(src)
            end
            local sync_err = Cache.get_url_error(src)
            if sync_err then
              first_err = first_err or sync_err
            elseif not first_pending then
              local safe = Format.sanitize_url(src)
              first_pending = { kind = "fetching", url = safe, raw_url = src, message = "fetching " .. safe }
            end
          end
        else
          local sp = M.load_file(src, buf_dir)
          if sp then return sp, nil, nil end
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

  if first_err then
    return nil, first_err.message, first_err
  end
  if first_pending then
    return nil, first_pending.message, first_pending
  end

  return nil, nil, nil
end

--- Load a local file or remote URL as the active manual OpenAPI spec (race-free via manual_seq).
---@param source string File path or HTTP(S) URL
---@param on_done? fun(spec: NuntioOpenApiSpec|nil, err_msg: string|nil, err_obj?: NuntioOpenApiFetchError)
---@param opts? { base_dir?: string, force?: boolean, timeout_sec?: integer, max_redirects?: integer, curl_bin?: string }
function M.load(source, on_done, opts)
  opts = opts or {}
  source = Utils.trim(source or "")
  if source == "" then
    if on_done then on_done(nil, "empty OpenAPI source", { kind = "invalid_url", message = "empty OpenAPI source" }) end
    return
  end

  if M.is_url(source) then
    Cache.trust_url(source)
    local seq, gen = Cache.begin_manual(source)
    sync_manual_fields()

    M.load_url(source, function(spec, err_msg, err_obj)
      if spec then
        Cache.commit_manual(seq, gen, source, spec)
        sync_manual_fields()
      end
      if on_done then on_done(spec, err_msg, err_obj) end
    end, {
      force = opts.force,
      trust = true,
      timeout_sec = opts.timeout_sec,
      max_redirects = opts.max_redirects,
      curl_bin = opts.curl_bin,
    })
    return
  end

  local spec, err = M.load_file(source, opts.base_dir)
  if spec then
    Cache.set_manual_sync(spec.source, spec)
    sync_manual_fields()
    refresh_open_diagnostics()
  end
  if on_done then
    on_done(spec, err, err and { kind = "parse", message = err } or nil)
  end
end

--- Reload cached specs for the current buffer/workspace, clearing failed-fetch caches and retrying.
---@param bufnr? integer
function M.reload(bufnr)
  bufnr = bufnr or vim.api.nvim_get_current_buf()
  Cache.clear_files()
  Cache.invalidate_all_urls()

  local _, manual_src = Cache.get_manual()
  if manual_src then
    Cache.clear_manual_spec()
    sync_manual_fields()
    M.load(manual_src, function(spec, err)
      if spec then
        vim.notify(string.format("Nuntio OpenAPI: reloaded %s (%d endpoints)", spec.title, #spec.endpoints), vim.log.levels.INFO)
      else
        vim.notify(format_notice(err or "reload failed"), vim.log.levels.ERROR)
      end
    end, { force = true })
    return
  end

  -- If buffer has a `# @openapi <url>` directive, explicitly reload & trust it
  if bufnr and vim.api.nvim_buf_is_valid(bufnr) and Utils.is_http_document(bufnr) then
    local dir_src = M.extract_directive(vim.api.nvim_buf_get_lines(bufnr, 0, -1, false))
    if dir_src and M.is_url(dir_src) then
      local safe = Format.sanitize_url(dir_src)
      vim.notify("Nuntio OpenAPI: reloading " .. safe .. "...", vim.log.levels.INFO)
      M.load_url(dir_src, function(spec, err)
        if spec then
          vim.notify(string.format("Nuntio OpenAPI: reloaded %s (%d endpoints)", spec.title, #spec.endpoints), vim.log.levels.INFO)
        else
          vim.notify(format_notice(err or "reload failed"), vim.log.levels.ERROR)
        end
      end, { force = true, trust = true })
      return
    end
  end

  local spec, err = M.get_for_buffer(bufnr)
  refresh_open_diagnostics()
  if spec then
    vim.notify(string.format("Nuntio OpenAPI: reloaded %s (%d endpoints)", spec.title, #spec.endpoints), vim.log.levels.INFO)
  elseif err then
    vim.notify(format_notice(err), vim.log.levels.INFO)
  else
    vim.notify("Nuntio OpenAPI: no active specification found to reload.", vim.log.levels.INFO)
  end
end

--- Clear manually loaded OpenAPI spec, cancel active fetches, clear all caches, trust, and in-memory session auth.
function M.clear()
  Cache.clear()
  Auth.clear_session_auth()
  sync_manual_fields()
  refresh_open_diagnostics()
end

--- Interactive in-memory authentication setup for a specific OpenAPI URL (`:Nuntio openapi auth [url]`).
--- Strictly user-invoked; NEVER called passively from LSP. Credentials stay in memory only.
---@param explicit_url? string
function M.prompt_auth(explicit_url)
  local function configure_for_url(target_url)
    target_url = Utils.trim(target_url or "")
    if target_url == "" then return end

    local parsed, url_err = Auth.parse_url(target_url)
    if not parsed then
      vim.notify("Nuntio OpenAPI: " .. tostring(url_err), vim.log.levels.ERROR)
      return
    end

    local safe = Format.sanitize_url(target_url)
    local src_cfg = Auth.find_source_config(target_url)
    local oa_cfg = Config.get().openapi or {}
    local allow_http = (src_cfg and src_cfg.allow_insecure_http == true) or (oa_cfg.allow_insecure_http == true)
    if parsed.scheme ~= "https" and not allow_http then
      vim.notify(
        string.format(
          "Nuntio OpenAPI: refusing to send credentials over insecure http:// for %s (use https:// or set openapi.allow_insecure_http = true for local dev)",
          safe
        ),
        vim.log.levels.ERROR
      )
      return
    end

    local choices = {
      { id = "bearer", label = "Bearer token (Authorization: Bearer <token>)" },
      { id = "header", label = "Custom header (e.g. X-Docs-Token / X-API-Key)" },
      { id = "basic", label = "HTTP Basic auth (username + password)" },
    }
    if Auth.has_session_auth(target_url) then
      table.insert(choices, { id = "clear", label = "Clear in-memory session credentials for this URL" })
    end

    local function apply_and_reload(auth_spec)
      local ok_set, set_err = Auth.set_session_auth(target_url, auth_spec, {
        allow_insecure_http = allow_http or nil,
      })
      if not ok_set then
        vim.notify("Nuntio OpenAPI: " .. tostring(set_err), vim.log.levels.ERROR)
        return
      end
      Cache.trust_url(target_url)
      Cache.invalidate_url(target_url)
      vim.notify("Nuntio OpenAPI: stored in-memory auth for " .. safe .. "; fetching spec...", vim.log.levels.INFO)

      local _, manual_src = Cache.get_manual()
      local on_loaded = function(spec, err)
        if spec then
          local ver = spec.version ~= "" and (" v" .. spec.version) or ""
          vim.notify(
            string.format("Nuntio OpenAPI: loaded %s%s (%d endpoints)", spec.title, ver, #spec.endpoints),
            vim.log.levels.INFO
          )
        else
          vim.notify(format_notice(err or "failed to fetch specification"), vim.log.levels.ERROR)
        end
      end

      if manual_src and Cache.url_key(manual_src) == Cache.url_key(target_url) then
        M.load(target_url, on_loaded, { force = true })
      else
        M.load_url(target_url, on_loaded, { force = true, trust = true })
      end
    end

    vim.ui.select(choices, {
      prompt = "OpenAPI session auth for " .. safe .. " (in-memory only):",
      format_item = function(item) return item.label end,
    }, function(choice)
      if not choice then return end

      if choice.id == "clear" then
        Auth.clear_session_auth(target_url)
        Cache.invalidate_url(target_url)
        refresh_open_diagnostics()
        vim.notify("Nuntio OpenAPI: cleared in-memory auth for " .. safe, vim.log.levels.INFO)
        return
      end

      if choice.id == "bearer" then
        vim.fn.inputsave()
        local token = vim.fn.inputsecret("Bearer token (in-memory only): ")
        vim.fn.inputrestore()
        if not token or token == "" then return end
        local ok_v, v_err = Auth.validate_secret_value(token, "bearer token")
        if not ok_v then
          vim.notify("Nuntio OpenAPI: " .. tostring(v_err), vim.log.levels.ERROR)
          return
        end
        apply_and_reload({ type = "bearer", _secret = token })

      elseif choice.id == "header" then
        vim.ui.input({ prompt = "Auth header name (e.g. X-Docs-Token): " }, function(hname)
          hname = Utils.trim(hname or "")
          if hname == "" then return end
          local ok_n, n_err = Auth.validate_header_name(hname)
          if not ok_n then
            vim.notify("Nuntio OpenAPI: " .. tostring(n_err), vim.log.levels.ERROR)
            return
          end
          vim.fn.inputsave()
          local val = vim.fn.inputsecret(hname .. " value (in-memory only): ")
          vim.fn.inputrestore()
          if not val or val == "" then return end
          local ok_v, v_err = Auth.validate_secret_value(val, "header value")
          if not ok_v then
            vim.notify("Nuntio OpenAPI: " .. tostring(v_err), vim.log.levels.ERROR)
            return
          end
          apply_and_reload({ type = "header", name = hname, _secret = val })
        end)

      elseif choice.id == "basic" then
        vim.ui.input({ prompt = "Basic auth username: " }, function(user)
          if not user or user == "" then return end
          if user:find(":", 1, true) then
            vim.notify("Nuntio OpenAPI: basic auth username cannot contain ':'", vim.log.levels.ERROR)
            return
          end
          local ok_u, u_err = Auth.validate_secret_value(user, "username")
          if not ok_u then
            vim.notify("Nuntio OpenAPI: " .. tostring(u_err), vim.log.levels.ERROR)
            return
          end
          vim.fn.inputsave()
          local pass = vim.fn.inputsecret("Basic auth password (in-memory only): ")
          vim.fn.inputrestore()
          if pass == nil then return end
          local ok_p, p_err = Auth.validate_secret_value(pass, "password")
          if not ok_p then
            vim.notify("Nuntio OpenAPI: " .. tostring(p_err), vim.log.levels.ERROR)
            return
          end
          apply_and_reload({ type = "basic", _user = user, _pass = pass })
        end)
      end
    end)
  end

  local url = Utils.trim(explicit_url or "")
  if url == "" then
    url = M.find_buffer_url(0) or ""
  end
  if url ~= "" then
    configure_for_url(url)
  else
    vim.ui.input({ prompt = "OpenAPI spec URL to authenticate: " }, configure_for_url)
  end
end

--- Command handler for `:Nuntio openapi [path|url|status|reload|clear|auth [url]|trust [url]]`.
---@param ... string
function M.command(...)
  local raw_parts = {}
  for i = 1, select("#", ...) do
    local a = select(i, ...)
    if type(a) == "string" and Utils.trim(a) ~= "" then
      table.insert(raw_parts, Utils.trim(a))
    end
  end
  local full_arg = table.concat(raw_parts, " ")
  local first, rest = full_arg:match("^(%S+)%s*(.*)$")
  first = first or ""
  rest = Utils.trim(rest or "")

  if first == "" or first == "status" then
    local spec, msg, meta = M.get_for_buffer(0)
    if spec then
      local ver = spec.version ~= "" and (" v" .. spec.version) or ""
      local auth_suffix = ""
      if M.is_url(spec.source) then
        auth_suffix = " · auth: " .. Auth.describe_status(spec.source)
      end
      vim.notify(
        string.format(
          "Nuntio OpenAPI: %s%s · %d endpoints (%s)%s",
          spec.title,
          ver,
          #spec.endpoints,
          spec.source,
          auth_suffix
        ),
        vim.log.levels.INFO
      )
    elseif meta and meta.kind and meta.kind ~= "fetching" and meta.kind ~= "untrusted" then
      vim.notify(format_notice(msg), vim.log.levels.WARN)
    elseif msg then
      vim.notify(format_notice(msg), vim.log.levels.INFO)
    else
      vim.notify(
        "Nuntio OpenAPI: no active spec. Run `:Nuntio openapi <path|url>` or add `# @openapi <path|url>`.",
        vim.log.levels.INFO
      )
    end
    return
  end

  if first == "reload" then
    M.reload(0)
    return
  end

  if first == "clear" then
    M.clear()
    vim.notify("Nuntio OpenAPI: cleared loaded specification cache and in-memory auth.", vim.log.levels.INFO)
    return
  end

  if first == "auth" then
    M.prompt_auth(rest ~= "" and rest or nil)
    return
  end

  if first == "trust" then
    local target = rest ~= "" and rest or M.find_buffer_url(0)
    if not target or target == "" then
      vim.notify("Nuntio OpenAPI: specify a URL to trust or open a buffer with `# @openapi <url>`.", vim.log.levels.WARN)
      return
    end
    local parsed, url_err = Auth.parse_url(target)
    if not parsed then
      vim.notify("Nuntio OpenAPI: " .. tostring(url_err), vim.log.levels.ERROR)
      return
    end
    local safe = Format.sanitize_url(target)
    Cache.trust_url(target)
    Cache.invalidate_url(target)
    vim.notify("Nuntio OpenAPI: trusted " .. safe .. "; fetching...", vim.log.levels.INFO)
    M.load_url(target, function(spec, err)
      if spec then
        local ver = spec.version ~= "" and (" v" .. spec.version) or ""
        vim.notify(
          string.format("Nuntio OpenAPI: loaded %s%s (%d endpoints)", spec.title, ver, #spec.endpoints),
          vim.log.levels.INFO
        )
      else
        vim.notify(format_notice(err or "failed to fetch specification"), vim.log.levels.ERROR)
      end
    end, { force = true, trust = true })
    return
  end

  local source = full_arg
  local bname = vim.api.nvim_buf_get_name(0)
  local base_dir = (bname ~= "" and not bname:match("^nuntio://")) and vim.fs.dirname(bname) or vim.uv.cwd()
  if M.is_url(source) then
    vim.notify("Nuntio OpenAPI: fetching " .. Format.sanitize_url(source) .. "...", vim.log.levels.INFO)
  end
  M.load(source, function(spec, err)
    if spec then
      local ver = spec.version ~= "" and (" v" .. spec.version) or ""
      vim.notify(
        string.format("Nuntio OpenAPI: loaded %s%s (%d endpoints)", spec.title, ver, #spec.endpoints),
        vim.log.levels.INFO
      )
    else
      vim.notify(format_notice(err or "failed to load specification"), vim.log.levels.ERROR)
    end
  end, { base_dir = base_dir, force = true })
end

return M
