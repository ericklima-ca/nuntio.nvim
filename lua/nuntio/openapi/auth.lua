local Config = require("nuntio.config")
local Format = require("nuntio.ui.format")
local Utils = require("nuntio.utils")

local M = {}

---@class NuntioOpenApiAuthSpec
---@field type "bearer"|"header"|"basic"
---@field env? string OS env var name for bearer/header token
---@field name? string Header name (for type == "header")
---@field prefix? string Optional value prefix (for type == "header")
---@field user_env? string OS env var name for basic auth username
---@field pass_env? string OS env var name for basic auth password
---@field _secret? string In-memory only secret (never persisted or logged)
---@field _user? string In-memory only basic username
---@field _pass? string In-memory only basic password

---@class NuntioOpenApiSourceConfig
---@field auth? NuntioOpenApiAuthSpec
---@field headers? table<string, { env: string, prefix?: string }>
---@field scope? "exact"|"origin"
---@field allow_insecure_http? boolean

--- Strictly in-memory session credentials set via `:Nuntio openapi auth` (never written to disk).
--- Keyed by normalized exact URL (or origin when explicitly scoped).
---@type table<string, { auth: NuntioOpenApiAuthSpec, scope: "exact"|"origin", allow_insecure_http?: boolean }>
local session_auth = {}

--- Pure-Lua Base64 encoder fallback (Neovim >= 0.10 provides vim.base64.encode, kept safe for all builds).
---@param data string
---@return string
local function base64_encode(data)
  if vim.base64 and vim.base64.encode then
    return vim.base64.encode(data)
  end
  local b = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
  return ((data:gsub(".", function(x)
    local r, byte = "", x:byte()
    for i = 8, 1, -1 do
      r = r .. (byte % 2 ^ i - byte % 2 ^ (i - 1) > 0 and "1" or "0")
    end
    return r
  end) .. "0000"):gsub("%d%d%d?%d?%d?%d?", function(x)
    if #x < 6 then return "" end
    local c = 0
    for i = 1, 6 do
      c = c + (x:sub(i, i) == "1" and 2 ^ (6 - i) or 0)
    end
    return b:sub(c + 1, c + 1)
  end) .. ({ "", "==", "=" })[#data % 3 + 1])
end

--- Parse and validate an HTTP/HTTPS URL into normalized components.
---@param raw_url string
---@return { scheme: "http"|"https", host: string, port: integer, origin: string, path: string, query: string, normalized: string, has_path: boolean }|nil, string|nil
function M.parse_url(raw_url)
  if type(raw_url) ~= "string" then
    return nil, "URL must be a string"
  end
  local url = Utils.trim(raw_url)
  if url == "" then
    return nil, "empty URL"
  end
  if url:find("[%z\r\n%s]") then
    return nil, "URL contains unsafe whitespace or control characters"
  end

  local scheme, rest = url:match("^([A-Za-z][A-Za-z0-9%+%-%.]*)://(.+)$")
  if not scheme or not rest then
    return nil, "invalid URL format"
  end
  scheme = scheme:lower()
  if scheme ~= "http" and scheme ~= "https" then
    return nil, string.format("unsupported protocol '%s://' (only http and https are allowed)", scheme)
  end

  -- Split authority from path/query/fragment
  local authority, path_and_more = rest:match("^([^/%?#]+)(.*)$")
  if not authority or authority == "" then
    return nil, "URL missing host"
  end

  -- Strip fragment
  path_and_more = (path_and_more or ""):gsub("#.*$", "")

  -- Reject embedded credentials in authority for security
  if authority:find("@", 1, true) then
    return nil, "embedded credentials in OpenAPI URL are not allowed; use opts.openapi.sources or :Nuntio openapi auth"
  end

  -- Parse host (IPv6 bracketed or hostname) and optional port
  local host, port_str
  if authority:sub(1, 1) == "[" then
    host, port_str = authority:match("^(%[[^%]]+%]):?(%d*)$")
  else
    host, port_str = authority:match("^([^:]+):?(%d*)$")
  end
  if not host or host == "" then
    return nil, "invalid URL authority"
  end
  host = host:lower()

  local default_port = (scheme == "https") and 443 or 80
  local port = (port_str and port_str ~= "") and tonumber(port_str) or default_port
  if not port or port < 1 or port > 65535 then
    return nil, "invalid URL port"
  end

  local origin = (port == default_port)
    and string.format("%s://%s", scheme, host)
    or string.format("%s://%s:%d", scheme, host, port)

  local path, query = path_and_more:match("^([^?]*)%??(.*)$")
  path = path or ""
  query = query or ""

  local has_path = (path ~= "" and path ~= "/") or query ~= ""
  local norm_path = path
  if norm_path ~= "" and norm_path ~= "/" then
    norm_path = norm_path:gsub("/+$", "")
  end
  local normalized = origin .. norm_path .. (query ~= "" and ("?" .. query) or "")

  return {
    scheme = scheme,
    host = host,
    port = port,
    origin = origin,
    path = norm_path ~= "" and norm_path or "/",
    query = query,
    normalized = normalized,
    has_path = has_path,
  }, nil
end

--- Check whether a parsed URL points to localhost / loopback.
---@param parsed_or_url table|string
---@return boolean
function M.is_localhost(parsed_or_url)
  local p = type(parsed_or_url) == "string" and M.parse_url(parsed_or_url) or parsed_or_url
  if not p or not p.host then return false end
  return p.host == "localhost" or p.host == "127.0.0.1" or p.host == "[::1]" or p.host == "::1"
end

--- Check whether two URLs share the exact same scheme, host, and port.
---@param url_a string
---@param url_b string
---@return boolean
function M.same_origin(url_a, url_b)
  local a = M.parse_url(url_a)
  local b = M.parse_url(url_b)
  if not a or not b then return false end
  return a.scheme == b.scheme and a.host == b.host and a.port == b.port
end

--- Validate an HTTP header name against RFC 9110 token characters.
---@param name string
---@return boolean, string|nil
function M.validate_header_name(name)
  if type(name) ~= "string" or name == "" then
    return false, "header name must be a non-empty string"
  end
  if not name:match("^[A-Za-z0-9!#$%%&'*+%-%._`|~]+$") then
    return false, string.format("unsafe HTTP header name '%s'", name:gsub("[%c]", "?"))
  end
  return true, nil
end

--- Reject carriage returns, newlines, NUL bytes, and other unsafe control characters in credential values.
---@param value string
---@param label? string
---@return boolean, string|nil
function M.validate_secret_value(value, label)
  label = label or "credential"
  if type(value) ~= "string" then
    return false, label .. " must be a string"
  end
  if value:find("[\r\n%z]") then
    return false, label .. " contains forbidden CR/LF/NUL characters"
  end
  -- Also reject other ASCII control characters (except horizontal tab 0x09)
  for i = 1, #value do
    local b = value:byte(i)
    if (b < 32 and b ~= 9) or b == 127 then
      return false, label .. " contains unsafe control characters"
    end
  end
  return true, nil
end

--- Safely escape a string value for curl `-K -` double-quoted config syntax.
--- Rejects CR/LF/NUL so config-directive injection is impossible.
---@param value string
---@return string|nil escaped, string|nil err
function M.escape_curl_config_value(value)
  local ok, err = M.validate_secret_value(value, "curl config value")
  if not ok then
    return nil, err
  end
  local escaped = value
    :gsub("\\", "\\\\")
    :gsub('"', '\\"')
    :gsub("\t", "\\t")
  return '"' .. escaped .. '"', nil
end

--- Find the matching source config for `url`:
--- Exact normalized URL match always takes precedence over origin-wide match.
--- A configured key with a path ONLY matches that exact URL unless `scope == "origin"`.
---@param url string
---@return NuntioOpenApiSourceConfig|nil cfg
---@return "session"|"config"|nil origin_kind
---@return "exact"|"origin"|nil match_scope
function M.find_source_config(url)
  local parsed = M.parse_url(url)
  if not parsed then
    return nil, nil, nil
  end

  -- 1. Check in-memory session auth first (exact URL match, then origin match)
  if session_auth[parsed.normalized] then
    return session_auth[parsed.normalized], "session", "exact"
  end
  local sess_orig = session_auth[parsed.origin]
  if sess_orig and sess_orig.scope == "origin" then
    return sess_orig, "session", "origin"
  end

  -- 2. Check configured `opts.openapi.sources`
  local oa_cfg = Config.get().openapi or {}
  local sources = oa_cfg.sources
  if type(sources) ~= "table" then
    return nil, nil, nil
  end

  local origin_match = nil
  local sorted_keys = vim.tbl_keys(sources)
  table.sort(sorted_keys)
  for _, key in ipairs(sorted_keys) do
    local src_cfg = sources[key]
    if type(key) == "string" and type(src_cfg) == "table" then
      local kp = M.parse_url(key)
      if kp then
        if kp.normalized == parsed.normalized then
          return src_cfg, "config", "exact"
        end
        local is_origin_rule = (not kp.has_path) or src_cfg.scope == "origin"
        if is_origin_rule and kp.origin == parsed.origin and not origin_match then
          origin_match = src_cfg
        end
      end
    end
  end

  if origin_match then
    return origin_match, "config", "origin"
  end

  return nil, nil, nil
end

--- Check whether a remote URL is explicitly configured in `opts.openapi.sources` or `opts.openapi.spec` or session auth.
---@param url string
---@return boolean
function M.is_configured_source(url)
  local cfg = M.find_source_config(url)
  if cfg then return true end

  local parsed = M.parse_url(url)
  if not parsed then return false end

  local oa_cfg = Config.get().openapi or {}
  local specs = oa_cfg.spec
  if type(specs) == "string" then specs = { specs } end
  if type(specs) == "table" then
    for _, s in ipairs(specs) do
      if type(s) == "string" then
        local sp = M.parse_url(s)
        if sp and sp.normalized == parsed.normalized then
          return true
        end
      end
    end
  end
  return false
end

--- Read a credential strictly from OS environment (`vim.env`), never from `.http` env files or Store.globals.
---@param env_name string
---@return string|nil
local function read_os_env(env_name)
  if type(env_name) ~= "string" or env_name == "" then
    return nil
  end
  local val = vim.env[env_name]
  if type(val) ~= "string" or val == "" then
    return nil
  end
  return val
end

--- Resolve concrete HTTP headers to send when fetching `url`.
--- Enforces HTTPS for authenticated requests (unless explicitly overridden), strict `vim.env` reading,
--- and RFC 9110 / curl-config safety validation.
---@param url string
---@return { headers: { name: string, value: string }[], has_auth: boolean, summary: string, origin_kind?: "session"|"config", match_scope?: "exact"|"origin" }|nil result
---@return { kind: string, message: string, missing_env?: string }|nil err
function M.resolve_headers(url)
  local parsed, url_err = M.parse_url(url)
  if not parsed then
    return nil, { kind = "invalid_url", message = "OpenAPI: " .. tostring(url_err) }
  end

  local src_cfg, origin_kind, match_scope = M.find_source_config(url)
  if not src_cfg or (not src_cfg.auth and not src_cfg.headers) then
    return {
      headers = {},
      has_auth = false,
      summary = "none",
    }, nil
  end

  local oa_cfg = Config.get().openapi or {}
  local allow_http = (src_cfg.allow_insecure_http == true) or (oa_cfg.allow_insecure_http == true)
  local safe_url = Format.sanitize_url(url)

  -- Enforce HTTPS whenever credentials would be attached
  if parsed.scheme ~= "https" and not allow_http then
    return nil, {
      kind = "insecure_http",
      message = string.format(
        "OpenAPI: refusing to send credentials over insecure http:// for %s (use https:// or set allow_insecure_http = true for local dev)",
        safe_url
      ),
    }
  end

  local headers = {}
  local summary_parts = {}

  -- 1. Resolve primary `auth` spec
  if type(src_cfg.auth) == "table" then
    local a = src_cfg.auth
    local atype = (a.type or "bearer"):lower()

    if atype == "bearer" then
      local token
      if a._secret ~= nil then
        token = a._secret
        table.insert(summary_parts, "bearer (in-memory session)")
      elseif a.env then
        token = read_os_env(a.env)
        if not token then
          return nil, {
            kind = "missing_env",
            missing_env = a.env,
            message = string.format("OpenAPI: auth env var '$%s' is not set for %s", a.env, safe_url),
          }
        end
        table.insert(summary_parts, "bearer via $" .. a.env)
      else
        return nil, {
          kind = "invalid_auth",
          message = "OpenAPI: bearer auth must specify `env` (OS environment variable name)",
        }
      end

      local ok_v, v_err = M.validate_secret_value(token, "bearer token")
      if not ok_v then
        return nil, { kind = "unsafe_credential", message = "OpenAPI: " .. tostring(v_err) }
      end
      table.insert(headers, { name = "Authorization", value = "Bearer " .. token })

    elseif atype == "header" then
      local hname = a.name
      local ok_n, n_err = M.validate_header_name(hname)
      if not ok_n then
        return nil, { kind = "invalid_auth", message = "OpenAPI: " .. tostring(n_err) }
      end
      local raw_val
      if a._secret ~= nil then
        raw_val = a._secret
        table.insert(summary_parts, hname .. " (in-memory session)")
      elseif a.env then
        raw_val = read_os_env(a.env)
        if not raw_val then
          return nil, {
            kind = "missing_env",
            missing_env = a.env,
            message = string.format("OpenAPI: auth env var '$%s' is not set for %s", a.env, safe_url),
          }
        end
        table.insert(summary_parts, hname .. " via $" .. a.env)
      else
        return nil, {
          kind = "invalid_auth",
          message = "OpenAPI: header auth must specify `env` (OS environment variable name)",
        }
      end

      local prefix = type(a.prefix) == "string" and a.prefix or ""
      local full_val = prefix .. raw_val
      local ok_v, v_err = M.validate_secret_value(full_val, "header credential")
      if not ok_v then
        return nil, { kind = "unsafe_credential", message = "OpenAPI: " .. tostring(v_err) }
      end
      table.insert(headers, { name = hname, value = full_val })

    elseif atype == "basic" then
      local user, pass
      if a._user ~= nil or a._pass ~= nil then
        user = a._user or ""
        pass = a._pass or ""
        table.insert(summary_parts, "basic (in-memory session)")
      elseif a.user_env and a.pass_env then
        user = read_os_env(a.user_env)
        if not user then
          return nil, {
            kind = "missing_env",
            missing_env = a.user_env,
            message = string.format("OpenAPI: basic auth env var '$%s' is not set for %s", a.user_env, safe_url),
          }
        end
        pass = read_os_env(a.pass_env)
        if not pass then
          return nil, {
            kind = "missing_env",
            missing_env = a.pass_env,
            message = string.format("OpenAPI: basic auth env var '$%s' is not set for %s", a.pass_env, safe_url),
          }
        end
        table.insert(summary_parts, string.format("basic via $%s/$%s", a.user_env, a.pass_env))
      else
        return nil, {
          kind = "invalid_auth",
          message = "OpenAPI: basic auth must specify `user_env` and `pass_env`",
        }
      end

      local ok_u, u_err = M.validate_secret_value(user, "basic auth username")
      if not ok_u then
        return nil, { kind = "unsafe_credential", message = "OpenAPI: " .. tostring(u_err) }
      end
      if user:find(":", 1, true) then
        return nil, { kind = "unsafe_credential", message = "OpenAPI: basic auth username cannot contain ':'" }
      end
      local ok_p, p_err = M.validate_secret_value(pass, "basic auth password")
      if not ok_p then
        return nil, { kind = "unsafe_credential", message = "OpenAPI: " .. tostring(p_err) }
      end
      table.insert(headers, { name = "Authorization", value = "Basic " .. base64_encode(user .. ":" .. pass) })
    else
      return nil, {
        kind = "invalid_auth",
        message = string.format("OpenAPI: unknown auth type '%s' (expected bearer, header, or basic)", tostring(a.type)),
      }
    end
  end

  -- 2. Resolve optional `headers` map (strictly env-var backed: `{ ["X-Docs-Token"] = { env = "..." } }`)
  if type(src_cfg.headers) == "table" then
    local hkeys = vim.tbl_keys(src_cfg.headers)
    table.sort(hkeys)
    for _, hname in ipairs(hkeys) do
      local spec = src_cfg.headers[hname]
      local ok_n, n_err = M.validate_header_name(hname)
      if not ok_n then
        return nil, { kind = "invalid_auth", message = "OpenAPI: " .. tostring(n_err) }
      end
      if type(spec) ~= "table" or type(spec.env) ~= "string" or spec.env == "" then
        return nil, {
          kind = "invalid_auth",
          message = string.format("OpenAPI: header '%s' must reference an OS env var via `{ env = \"VAR_NAME\" }`", hname),
        }
      end
      local val = read_os_env(spec.env)
      if not val then
        return nil, {
          kind = "missing_env",
          missing_env = spec.env,
          message = string.format("OpenAPI: header env var '$%s' for '%s' is not set for %s", spec.env, hname, safe_url),
        }
      end
      local full_val = (type(spec.prefix) == "string" and spec.prefix or "") .. val
      local ok_v, v_err = M.validate_secret_value(full_val, "header '" .. hname .. "'")
      if not ok_v then
        return nil, { kind = "unsafe_credential", message = "OpenAPI: " .. tostring(v_err) }
      end
      table.insert(headers, { name = hname, value = full_val })
      table.insert(summary_parts, hname .. " via $" .. spec.env)
    end
  end

  return {
    headers = headers,
    has_auth = #headers > 0,
    summary = #summary_parts > 0 and table.concat(summary_parts, ", ") or "none",
    origin_kind = origin_kind,
    match_scope = match_scope,
  }, nil
end

--- Describe configured/session auth status for `url` without EVER exposing secret values.
---@param url string
---@return string
function M.describe_status(url)
  local parsed = M.parse_url(url)
  if not parsed then return "none" end

  local src_cfg, origin_kind, match_scope = M.find_source_config(url)
  if not src_cfg then
    return "none"
  end

  local scope_lbl = match_scope and (" [" .. match_scope .. "]") or ""
  local res, err = M.resolve_headers(url)
  if res then
    return res.summary .. scope_lbl
  end
  if err and err.kind == "missing_env" then
    return string.format("$%s (NOT SET)%s", tostring(err.missing_env), scope_lbl)
  end
  if err and err.kind == "insecure_http" then
    return "blocked (http:// requires allow_insecure_http = true)"
  end
  return (origin_kind or "configured") .. " (invalid)"
end

--- Store in-memory session credentials for a specific OpenAPI URL (never persisted to disk).
---@param url string
---@param auth_spec NuntioOpenApiAuthSpec
---@param opts? { scope?: "exact"|"origin", allow_insecure_http?: boolean }
---@return boolean ok, string|nil err
function M.set_session_auth(url, auth_spec, opts)
  opts = opts or {}
  local parsed, err = M.parse_url(url)
  if not parsed then
    return false, err
  end
  if type(auth_spec) ~= "table" then
    return false, "invalid auth specification"
  end

  local scope = opts.scope == "origin" and "origin" or "exact"
  local key = (scope == "origin") and parsed.origin or parsed.normalized
  session_auth[key] = {
    auth = vim.deepcopy(auth_spec),
    scope = scope,
    allow_insecure_http = opts.allow_insecure_http,
  }
  return true, nil
end

--- Clear in-memory session credentials for a specific URL (or all session credentials when nil).
---@param url? string
function M.clear_session_auth(url)
  if not url then
    session_auth = {}
    return
  end
  local parsed = M.parse_url(url)
  if parsed then
    session_auth[parsed.normalized] = nil
    session_auth[parsed.origin] = nil
  end
end

--- Check whether any in-memory session credentials exist for a URL.
---@param url string
---@return boolean
function M.has_session_auth(url)
  local parsed = M.parse_url(url)
  if not parsed then return false end
  return session_auth[parsed.normalized] ~= nil
    or (session_auth[parsed.origin] ~= nil and session_auth[parsed.origin].scope == "origin")
end

return M
