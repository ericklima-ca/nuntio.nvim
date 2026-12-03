local Auth = require("nuntio.openapi.auth")
local Config = require("nuntio.config")
local Format = require("nuntio.ui.format")
local Utils = require("nuntio.utils")

local M = {}

M.DEFAULT_TIMEOUT_SEC = 15
M.MAX_REDIRECTS = 5

local REDIRECT_STATUSES = {
  [301] = true,
  [302] = true,
  [303] = true,
  [307] = true,
  [308] = true,
}

local STATUS_REASONS = {
  [400] = "Bad Request",
  [401] = "Unauthorized",
  [403] = "Forbidden",
  [404] = "Not Found",
  [405] = "Method Not Allowed",
  [408] = "Request Timeout",
  [429] = "Too Many Requests",
  [500] = "Internal Server Error",
  [502] = "Bad Gateway",
  [503] = "Service Unavailable",
  [504] = "Gateway Timeout",
}

---@class NuntioOpenApiFetchError
---@field kind "auth"|"http"|"sso_html"|"missing_env"|"insecure_http"|"insecure_redirect"|"redirect_limit"|"redirect_loop"|"invalid_redirect"|"invalid_url"|"invalid_auth"|"unsafe_credential"|"network"|"parse"|"untrusted"
---@field message string
---@field status? integer
---@field url? string
---@field missing_env? string

---@class NuntioOpenApiFetchResponse
---@field status integer
---@field status_text string
---@field protocol string
---@field headers table<string, string>
---@field body string
---@field final_url string
---@field redirected boolean
---@field redirected_cross_origin boolean

---@class NuntioOpenApiFetchHandle
---@field cancelled boolean
---@field cancel fun(self: NuntioOpenApiFetchHandle)

--- Escape literal characters for Lua string.gsub pattern replacement.
---@param s string
---@return string
local function escape_lua_pattern(s)
  return (s:gsub("([%^%$%(%)%%%.%[%]%*%+%-%?])", "%%%1"))
end

--- Redact known secret values and URL credentials/tokens from error messages.
---@param text string
---@param secrets? string[]
---@return string
function M.sanitize_error_text(text, secrets)
  local out = tostring(text or "")
  for _, sec in ipairs(secrets or {}) do
    if type(sec) == "string" and #sec >= 4 then
      out = out:gsub(escape_lua_pattern(sec), "***")
    end
  end
  out = out:gsub("https?://[^%s'\"<>]+", function(u)
    return Format.sanitize_url(u)
  end)
  out = out:gsub("[\r\n]+", " ")
  return Utils.trim(out)
end

--- Build the curl argv array.
--- `-q` MUST be the very first argument so curl ignores any ambient `~/.curlrc`.
--- URLs and credentials are NEVER placed in argv; they are sent via stdin (`-K -`).
---@param curl_bin? string
---@return string[]
function M.build_curl_args(curl_bin)
  local bin = curl_bin or Config.get().curl_path or "curl"
  return { bin, "-q", "-sS", "-K", "-" }
end

--- Build curl `-K -` stdin configuration safely.
--- Rejects invalid URLs, unsafe header names, and CR/LF/NUL injection.
---@param url string
---@param headers? { name: string, value: string }[]
---@param opts? { timeout_sec?: integer }
---@return string|nil cfg_str, string|nil err
function M.build_curl_config(url, headers, opts)
  opts = opts or {}
  local parsed, url_err = Auth.parse_url(url)
  if not parsed then
    return nil, url_err or "invalid URL"
  end

  local clean_url = Utils.trim(url)
  local escaped_url, u_esc_err = Auth.escape_curl_config_value(clean_url)
  if not escaped_url then
    return nil, u_esc_err
  end

  local timeout = tonumber(opts.timeout_sec) or M.DEFAULT_TIMEOUT_SEC
  if timeout < 1 then timeout = 1 end

  local lines = {
    "silent",
    "show-error",
    "include",
    string.format("max-time = %d", math.floor(timeout)),
    'proto = "=http,https"',
  }

  local has_accept = false
  for _, h in ipairs(headers or {}) do
    if type(h) == "table" and h.name and h.value ~= nil then
      local ok_n, n_err = Auth.validate_header_name(h.name)
      if not ok_n then
        return nil, n_err
      end
      if h.name:lower() == "accept" then
        has_accept = true
      end
      local escaped_hdr, h_err = Auth.escape_curl_config_value(h.name .. ": " .. tostring(h.value))
      if not escaped_hdr then
        return nil, h_err
      end
      table.insert(lines, "header = " .. escaped_hdr)
    end
  end

  if not has_accept then
    table.insert(lines, 'header = "Accept: application/json, application/yaml, application/x-yaml, text/yaml, */*;q=0.1"')
  end

  table.insert(lines, "url = " .. escaped_url)
  return table.concat(lines, "\n") .. "\n", nil
end

--- Find the earliest HTTP header/body boundary (`\r\n\r\n` or `\n\n`) starting at `pos`.
---@param raw string
---@param pos integer
---@return integer|nil sep_start, integer|nil sep_end
local function find_header_boundary(raw, pos)
  local crlf_s, crlf_e = raw:find("\r\n\r\n", pos, true)
  local lf_s, lf_e = raw:find("\n\n", pos, true)
  if crlf_s and (not lf_s or crlf_s < lf_s) then
    return crlf_s, crlf_e
  end
  if lf_s then
    return lf_s, lf_e
  end
  return nil, nil
end

--- Parse curl `-i` stdout into HTTP protocol, status code, reason phrase, headers, and body.
--- Skips interim `1xx` header blocks and HTTP CONNECT proxy preambles.
---@param raw string
---@return { protocol: string, status: integer, status_text: string, headers: table<string, string>, body: string }|nil, string|nil
function M.parse_http_response(raw)
  if type(raw) ~= "string" or raw == "" then
    return nil, "empty HTTP response"
  end

  local pos = 1
  local max_blocks = 8
  for _ = 1, max_blocks do
    -- Skip any leading CR/LF before a status line
    while pos <= #raw and (raw:sub(pos, pos) == "\r" or raw:sub(pos, pos) == "\n") do
      pos = pos + 1
    end

    local sep_s, sep_e = find_header_boundary(raw, pos)
    local header_block, body
    if sep_s then
      header_block = raw:sub(pos, sep_s - 1)
      body = raw:sub(sep_e + 1)
    else
      header_block = raw:sub(pos)
      body = ""
    end

    local lines = Utils.split_lines(header_block)
    local status_line = Utils.trim(lines[1] or "")
    local proto, code_str, reason = status_line:match("^(HTTP/[%d%.]+)%s+(%d%d%d)%s*(.*)$")
    if not proto or not code_str then
      return nil, "invalid HTTP response status line"
    end

    local status = tonumber(code_str)
    reason = Utils.trim(reason or "")

    -- Skip interim 1xx responses (e.g. 100 Continue) when another HTTP header block follows
    if status >= 100 and status < 200 and body:match("^HTTP/[%d%.]+%s+%d%d%d") then
      pos = sep_e + 1
    -- Skip proxy tunnel preamble (`HTTP/1.1 200 Connection established`) if followed by real response
    elseif status == 200 and reason:lower():find("connection established", 1, true) and body:match("^HTTP/[%d%.]+%s+%d%d%d") then
      pos = sep_e + 1
    else
      local headers = {}
      for i = 2, #lines do
        local line = lines[i]
        local k, v = line:match("^([^:%s]+)%s*:%s*(.*)$")
        if k then
          local lk = k:lower()
          local tv = Utils.trim(v)
          if headers[lk] and lk == "www-authenticate" then
            headers[lk] = headers[lk] .. ", " .. tv
          else
            headers[lk] = tv
          end
        end
      end

      return {
        protocol = proto,
        status = status,
        status_text = reason,
        headers = headers,
        body = body,
      }, nil
    end
  end

  return nil, "too many interim HTTP header blocks"
end

--- Normalize RFC 3986 dot segments in an HTTP URL path.
---@param path string
---@return string
local function remove_dot_segments(path)
  local segs = {}
  local trailing_slash = path:sub(-1) == "/"
  for seg in path:gmatch("[^/]+") do
    if seg == ".." then
      table.remove(segs)
    elseif seg ~= "." then
      table.insert(segs, seg)
    end
  end
  local out = "/" .. table.concat(segs, "/")
  if trailing_slash and out ~= "/" then
    out = out .. "/"
  end
  return out
end

--- Resolve a `Location` header relative to `current_url` per RFC 3986 and enforce security rules.
--- Rejects non-http(s) protocols, embedded userinfo, and HTTPS -> HTTP downgrades.
---@param current_url string
---@param location string
---@return string|nil next_url, NuntioOpenApiFetchError|nil err
function M.resolve_redirect_url(current_url, location)
  local cur_parsed, cur_err = Auth.parse_url(current_url)
  if not cur_parsed then
    return nil, { kind = "invalid_url", message = "OpenAPI: " .. tostring(cur_err) }
  end

  local loc = Utils.trim(location or "")
  if loc == "" then
    return nil, { kind = "invalid_redirect", message = "OpenAPI: redirect contained empty Location header" }
  end
  if loc:find("[%z\r\n%s]") then
    return nil, { kind = "invalid_redirect", message = "OpenAPI: redirect Location header contains unsafe characters" }
  end

  local candidate
  if loc:sub(1, 2) == "//" then
    candidate = cur_parsed.scheme .. ":" .. loc
  elseif loc:match("^[A-Za-z][A-Za-z0-9%+%-%.]*:") then
    candidate = loc
  elseif loc:sub(1, 1) == "/" then
    candidate = cur_parsed.origin .. loc
  elseif loc:sub(1, 1) == "?" then
    local raw_no_q = current_url:gsub("#.*$", ""):gsub("%?.*$", "")
    candidate = raw_no_q .. loc
  else
    -- Relative path: resolve against current URL's raw path directory (preserving trailing slash!)
    local raw_no_q = current_url:gsub("#.*$", ""):gsub("%?.*$", "")
    local raw_path = raw_no_q:match("^https?://[^/]+(/.*)$") or "/"
    local base_dir = raw_path:match("^(.*/)") or "/"
    local loc_path, loc_q = loc:match("^([^?#]*)(.*)$")
    local merged = remove_dot_segments(base_dir .. (loc_path or ""))
    candidate = cur_parsed.origin .. merged .. (loc_q or "")
  end

  -- HTTP request targets never include URL fragments (RFC 9110)
  candidate = candidate:gsub("#.*$", "")

  local next_parsed, next_err = Auth.parse_url(candidate)
  if not next_parsed then
    return nil, {
      kind = "invalid_redirect",
      message = "OpenAPI: refusing unsafe redirect target (" .. tostring(next_err) .. ")",
    }
  end

  -- Refuse HTTPS -> HTTP protocol downgrade
  if cur_parsed.scheme == "https" and next_parsed.scheme == "http" then
    return nil, {
      kind = "insecure_redirect",
      message = string.format(
        "OpenAPI: refusing insecure redirect downgrade from https:// to %s",
        Format.sanitize_url(candidate)
      ),
    }
  end

  return candidate, nil
end

--- Detect whether an HTTP 2xx response is actually an HTML / SSO login page instead of an OpenAPI spec.
---@param headers table<string, string>
---@param body string
---@return boolean
function M.is_html_response(headers, body)
  local ct = headers and headers["content-type"]
  if type(ct) == "string" then
    local media = Utils.trim(ct:match("^([^;]+)") or ""):lower()
    if media == "text/html" or media == "application/xhtml+xml" then
      return true
    end
  end

  if type(body) == "string" and body ~= "" then
    -- Strip optional UTF-8 BOM and leading whitespace
    local sample = body:gsub("^\239\187\191", ""):sub(1, 512)
    sample = Utils.trim(sample):lower()
    if sample:match("^<!doctype%s+html") or sample:match("^<html[%s>]") then
      return true
    end
  end

  return false
end

--- Evaluate a single HTTP response (non-redirect) into either success or a structured error.
---@param resp { protocol: string, status: integer, status_text: string, headers: table<string, string>, body: string }
---@param ctx { initial_url: string, current_url: string, has_auth: boolean, redirected_cross_origin: boolean, redirect_target_origin?: string }
---@return NuntioOpenApiFetchResponse|nil, NuntioOpenApiFetchError|nil
function M.validate_response(resp, ctx)
  local safe_initial = Format.sanitize_url(ctx.initial_url)
  local status = resp.status
  local reason = (resp.status_text and resp.status_text ~= "") and resp.status_text or (STATUS_REASONS[status] or "")
  local status_lbl = reason ~= "" and string.format("%d %s", status, reason) or tostring(status)

  if status == 401 or status == 403 then
    local hint
    if ctx.redirected_cross_origin and ctx.redirect_target_origin then
      hint = string.format(
        "redirected cross-origin to %s (credentials are not forwarded across origins)",
        ctx.redirect_target_origin
      )
    elseif ctx.has_auth then
      hint = "verify credentials in opts.openapi.sources or run :Nuntio openapi auth"
    else
      hint = "configure auth in opts.openapi.sources or run :Nuntio openapi auth"
    end
    return nil, {
      kind = "auth",
      status = status,
      url = safe_initial,
      message = string.format(
        "OpenAPI: authentication failed (HTTP %s) for %s — %s",
        status_lbl,
        safe_initial,
        hint
      ),
    }
  end

  if status < 200 or status >= 300 then
    return nil, {
      kind = "http",
      status = status,
      url = safe_initial,
      message = string.format("OpenAPI: HTTP %s fetching %s", status_lbl, safe_initial),
    }
  end

  if M.is_html_response(resp.headers, resp.body) then
    local extra = ""
    if ctx.redirected_cross_origin and ctx.redirect_target_origin then
      extra = string.format(" after redirect to %s", ctx.redirect_target_origin)
    end
    return nil, {
      kind = "sso_html",
      status = status,
      url = safe_initial,
      message = string.format(
        "OpenAPI: received HTML (likely an SSO login page%s) instead of a specification from %s — configure auth in opts.openapi.sources or run :Nuntio openapi auth",
        extra,
        safe_initial
      ),
    }
  end

  return {
    status = status,
    status_text = reason,
    protocol = resp.protocol,
    headers = resp.headers,
    body = resp.body,
    final_url = ctx.current_url,
    redirected = ctx.current_url ~= ctx.initial_url,
    redirected_cross_origin = ctx.redirected_cross_origin,
  }, nil
end

--- Asynchronously fetch an OpenAPI URL using hardened cURL transport with manual hop-by-hop redirects.
---@param url string
---@param on_done fun(resp: NuntioOpenApiFetchResponse|nil, err: NuntioOpenApiFetchError|nil)
---@param opts? { auth_headers?: { name: string, value: string }[], has_auth?: boolean, timeout_sec?: integer, max_redirects?: integer, curl_bin?: string }
---@return NuntioOpenApiFetchHandle
function M.fetch(url, on_done, opts)
  opts = opts or {}

  local active_proc = nil
  local handle = { cancelled = false }
  function handle:cancel()
    if self.cancelled then return end
    self.cancelled = true
    if active_proc then
      pcall(function() active_proc:kill("sigterm") end)
      active_proc = nil
    end
  end

  local function finish(resp, err)
    if handle.cancelled then return end
    if on_done then
      on_done(resp, err)
    end
  end

  local initial_parsed, url_err = Auth.parse_url(url)
  if not initial_parsed then
    vim.schedule(function()
      finish(nil, { kind = "invalid_url", message = "OpenAPI: " .. tostring(url_err) })
    end)
    return handle
  end

  local initial_headers = opts.auth_headers
  local has_auth = opts.has_auth
  if initial_headers == nil then
    local resolved, auth_err = Auth.resolve_headers(url)
    if auth_err then
      vim.schedule(function()
        finish(nil, auth_err)
      end)
      return handle
    end
    initial_headers = resolved.headers
    has_auth = resolved.has_auth
  end

  -- Collect raw secret values so we can scrub them if curl stderr ever mentions them
  local secrets = {}
  for _, h in ipairs(initial_headers or {}) do
    if type(h.value) == "string" and #h.value >= 4 then
      table.insert(secrets, h.value)
      local bare = h.value:match("^%S+%s+(.+)$")
      if bare and #bare >= 4 then
        table.insert(secrets, bare)
      end
    end
  end

  local max_redirects = tonumber(opts.max_redirects) or M.MAX_REDIRECTS
  local curl_args = M.build_curl_args(opts.curl_bin)
  local safe_initial = Format.sanitize_url(url)

  local visited = { [initial_parsed.normalized] = true }
  local still_same_origin = true
  local redirected_cross_origin = false
  local redirect_target_origin = nil

  local function do_hop(current_url, hop_num)
    if handle.cancelled then return end

    -- Only attach credentials while staying on the initial origin
    local hop_headers = still_same_origin and initial_headers or {}
    local cfg_str, cfg_err = M.build_curl_config(current_url, hop_headers, {
      timeout_sec = opts.timeout_sec,
    })
    if not cfg_str then
      vim.schedule(function()
        finish(nil, { kind = "unsafe_credential", message = "OpenAPI: " .. M.sanitize_error_text(cfg_err, secrets) })
      end)
      return
    end

    local ok_spawn, proc = pcall(vim.system, curl_args, { text = true, stdin = cfg_str }, function(res)
      vim.schedule(function()
        active_proc = nil
        if handle.cancelled then return end

        if res.code ~= 0 then
          local stderr = M.sanitize_error_text(res.stderr or "", secrets)
          if stderr == "" then
            stderr = string.format("curl exited with code %d fetching %s", res.code, safe_initial)
          else
            stderr = string.format("fetch failed for %s: %s", safe_initial, stderr)
          end
          finish(nil, { kind = "network", url = safe_initial, message = "OpenAPI: " .. stderr })
          return
        end

        local parsed_resp, parse_err = M.parse_http_response(res.stdout or "")
        if not parsed_resp then
          finish(nil, {
            kind = "network",
            url = safe_initial,
            message = string.format("OpenAPI: %s from %s", tostring(parse_err), safe_initial),
          })
          return
        end

        -- Manual redirect handling: check status, Location, protocol, downgrade, origin boundary
        if REDIRECT_STATUSES[parsed_resp.status] then
          local loc = parsed_resp.headers["location"]
          if not loc or Utils.trim(loc) == "" then
            finish(nil, {
              kind = "http",
              status = parsed_resp.status,
              url = safe_initial,
              message = string.format(
                "OpenAPI: HTTP %d redirect without Location header from %s",
                parsed_resp.status,
                safe_initial
              ),
            })
            return
          end

          if hop_num >= max_redirects then
            finish(nil, {
              kind = "redirect_limit",
              status = parsed_resp.status,
              url = safe_initial,
              message = string.format("OpenAPI: too many redirects (>%d) fetching %s", max_redirects, safe_initial),
            })
            return
          end

          local next_url, redir_err = M.resolve_redirect_url(current_url, loc)
          if not next_url then
            redir_err.status = parsed_resp.status
            redir_err.url = safe_initial
            finish(nil, redir_err)
            return
          end

          local next_parsed = Auth.parse_url(next_url)
          if next_parsed and visited[next_parsed.normalized] then
            finish(nil, {
              kind = "redirect_loop",
              status = parsed_resp.status,
              url = safe_initial,
              message = string.format("OpenAPI: redirect loop detected fetching %s", safe_initial),
            })
            return
          end
          if next_parsed then
            visited[next_parsed.normalized] = true
          end

          -- Enforce cross-origin credential boundary: once we leave initial origin, never send auth again
          if not Auth.same_origin(url, next_url) then
            still_same_origin = false
            redirected_cross_origin = true
            redirect_target_origin = next_parsed and next_parsed.origin or nil
          end

          do_hop(next_url, hop_num + 1)
          return
        end

        local valid_resp, valid_err = M.validate_response(parsed_resp, {
          initial_url = url,
          current_url = current_url,
          has_auth = has_auth == true,
          redirected_cross_origin = redirected_cross_origin,
          redirect_target_origin = redirect_target_origin,
        })
        finish(valid_resp, valid_err)
      end)
    end)

    if not ok_spawn then
      vim.schedule(function()
        finish(nil, {
          kind = "network",
          url = safe_initial,
          message = "OpenAPI: failed to spawn curl: " .. M.sanitize_error_text(proc, secrets),
        })
      end)
      return
    end
    active_proc = proc
  end

  do_hop(url, 0)
  return handle
end

return M
