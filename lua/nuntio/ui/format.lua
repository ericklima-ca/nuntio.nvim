local Config = require("nuntio.config")
local Grpc = require("nuntio.grpc")

local M = {}

--- Byte-size formatting uses decimal SI units (1 KB = 1,000 B, 1 MB = 1,000,000 B).
M.BYTE_UNIT_BASE = 1000

--- Query parameter names whose values are redacted in decorative metadata.
local SENSITIVE_QUERY_KEYS = {
  token = true,
  access_token = true,
  refresh_token = true,
  id_token = true,
  auth = true,
  authorization = true,
  api_key = true,
  apikey = true,
  key = true,
  secret = true,
  client_secret = true,
  password = true,
  passwd = true,
  pwd = true,
  sig = true,
  signature = true,
  session = true,
  session_id = true,
  jwt = true,
  bearer = true,
  credential = true,
  credentials = true,
  private_key = true,
}

--- Resolve the active icon style from `ui.icons`:
--- - `false`            -> "none"    (plain ASCII)
--- - `true` | "minimal" -> "minimal" (restrained monochrome Unicode, default)
--- - "emoji"            -> "emoji"   (opt-in tasteful little emojis)
--- - "nerd"             -> "nerd"    (opt-in Nerd Font glyphs)
---@return "none"|"minimal"|"emoji"|"nerd"
function M.icon_style()
  local cfg = Config.get()
  local icons = cfg.ui and cfg.ui.icons
  if icons == false then
    return "none"
  elseif icons == "emoji" then
    return "emoji"
  elseif icons == "nerd" then
    return "nerd"
  end
  return "minimal"
end

--- Whether decorative icons/symbols are enabled in configuration.
---@return boolean
function M.icons_enabled()
  return M.icon_style() ~= "none"
end

--- Optional tab icon prefix for response views (empty in minimal/none modes).
---@param view_id string
---@return string
function M.tab_icon(view_id)
  local style = M.icon_style()
  if style == "emoji" then
    local map = {
      body = "📄 ",
      headers = "📋 ",
      headers_body = "📑 ",
      chain = "🔗 ",
      tests = "🧪 ",
      stats = "📊 ",
      verbose = "🔌 ",
    }
    return map[view_id] or ""
  elseif style == "nerd" then
    local map = {
      body = "󰖟 ",
      headers = "󰒚 ",
      headers_body = "󱂛 ",
      chain = "󰌷 ",
      tests = "󰙨 ",
      stats = "󰄬 ",
      verbose = "󰆼 ",
    }
    return map[view_id] or ""
  end
  return ""
end

--- Optional metric/section prefix (empty in minimal/none modes).
---@param kind "duration"|"size"|"env"|"history"|"filter"|"chain"|"tests"|"stats"|"load"
---@return string
function M.metric_prefix(kind)
  local style = M.icon_style()
  if style == "emoji" then
    local map = {
      duration = "⏱ ",
      size = "📦 ",
      env = "🌐 ",
      history = "📜 ",
      filter = "🔍 ",
      chain = "🔗 ",
      tests = "🧪 ",
      stats = "📊 ",
      load = "⚡ ",
    }
    return map[kind] or ""
  elseif style == "nerd" then
    local map = {
      duration = "󱎫 ",
      size = "󰆼 ",
      env = "󰏚 ",
      history = "󰋚 ",
      filter = "󰈲 ",
      chain = "󰌷 ",
      tests = "󰙨 ",
      stats = "󰄬 ",
      load = "󰓅 ",
    }
    return map[kind] or ""
  end
  return ""
end

--- Optional semantic status icon prefix (empty in minimal/none modes).
--- Accepts either an HTTP status number or a response table (protocol-aware).
---@param status_or_resp? number|table
---@return string
function M.status_icon(status_or_resp)
  local style = M.icon_style()
  if style == "none" or style == "minimal" then
    return ""
  end
  local cls
  if type(status_or_resp) == "table" then
    if Grpc.is_grpc(status_or_resp) then
      if status_or_resp.stream and status_or_resp.stream.state == "open" then
        cls = "1xx"
      else
        local code = status_or_resp.grpc_status ~= nil and status_or_resp.grpc_status or status_or_resp.status
        cls = tonumber(code) == 0 and "2xx" or "error"
      end
    else
      cls = M.status_class(status_or_resp.status)
    end
  else
    cls = M.status_class(status_or_resp)
  end
  if style == "emoji" then
    if cls == "2xx" then return "✅ "
    elseif cls == "3xx" then return "↪ "
    elseif cls == "4xx" then return "⚠ "
    elseif cls == "5xx" or cls == "error" then return "❌ "
    else return "ℹ " end
  elseif style == "nerd" then
    if cls == "2xx" then return "✔ "
    elseif cls == "3xx" then return "󰁔 "
    elseif cls == "4xx" then return "󰅚 "
    elseif cls == "5xx" or cls == "error" then return "󰚌 "
    else return "󰋼 " end
  end
  return ""
end

--- Return a restrained symbol for the active icon style.
---@param kind string
---@return string
function M.symbol(kind)
  local style = M.icon_style()
  local fancy = style ~= "none"
  if kind == "ok" then
    if style == "emoji" then return "✅" end
    return fancy and "✔" or "OK"
  elseif kind == "fail" then
    if style == "emoji" then return "❌" end
    return fancy and "✘" or "FAIL"
  elseif kind == "warn" then
    if style == "emoji" then return "⚠" end
    return "!"
  elseif kind == "loading" then
    if style == "emoji" then return "⏳" end
    return fancy and "…" or "..."
  elseif kind == "sep" then
    return fancy and " · " or " | "
  elseif kind == "ellipsis" then
    return fancy and "…" or "..."
  elseif kind == "active" then
    return fancy and "▸" or ">"
  elseif kind == "displayed" then
    return fancy and "●" or "*"
  elseif kind == "filter" then
    if style == "emoji" then return "🔍" end
    if style == "nerd" then return "󰈲" end
    return "filter:"
  elseif kind == "arrow" then
    return "->"
  end
  return ""
end

--- Format latency duration in milliseconds using consistent human-readable units.
--- Examples: 42ms, 850ms, 1.24s, 2.60s, 1m 12s
---@param ms? number
---@return string
function M.format_duration(ms)
  ms = tonumber(ms) or 0
  if ms < 0 then ms = 0 end
  if ms < 1000 then
    return string.format("%dms", math.floor(ms + 0.5))
  elseif ms < 60000 then
    return string.format("%.2fs", ms / 1000)
  else
    local total_secs = math.floor(ms / 1000 + 0.5)
    local mins = math.floor(total_secs / 60)
    local secs = total_secs % 60
    return string.format("%dm %ds", mins, secs)
  end
end

--- Format byte counts using decimal SI units (1 KB = 1,000 B, 1 MB = 1,000 KB).
--- Examples: 36 B, 1.2 KB, 245 KB, 1.4 MB
---@param bytes? number
---@return string
function M.format_bytes(bytes)
  bytes = tonumber(bytes) or 0
  if bytes < 0 then bytes = 0 end
  if bytes < 1000 then
    return string.format("%d B", math.floor(bytes + 0.5))
  elseif bytes < 100000 then
    return string.format("%.1f KB", bytes / 1000)
  elseif bytes < 1000000 then
    return string.format("%.0f KB", bytes / 1000)
  elseif bytes < 100000000 then
    return string.format("%.1f MB", bytes / 1000000)
  elseif bytes < 1000000000 then
    return string.format("%.0f MB", bytes / 1000000)
  else
    return string.format("%.1f GB", bytes / 1000000000)
  end
end

--- Compute response byte size from stats or raw body.
---@param resp? table
---@return integer
function M.response_size(resp)
  if not resp then return 0 end
  local dl = resp.stats and tonumber(resp.stats.size_download)
  if dl and dl > 0 then
    return math.floor(dl)
  end
  if type(resp.raw_body) == "string" and #resp.raw_body > 0 then
    return #resp.raw_body
  end
  if type(resp.body) == "string" then
    return #resp.body
  end
  return 0
end

--- Classify an HTTP status code into a semantic class.
---@param status? number
---@return "1xx"|"2xx"|"3xx"|"4xx"|"5xx"|"error"
function M.status_class(status)
  status = tonumber(status) or 0
  if status >= 100 and status < 200 then
    return "1xx"
  elseif status >= 200 and status < 300 then
    return "2xx"
  elseif status >= 300 and status < 400 then
    return "3xx"
  elseif status >= 400 and status < 500 then
    return "4xx"
  elseif status >= 500 then
    return "5xx"
  end
  return "error"
end

--- Standard HTTP reason phrase fallback when servers omit status_text (e.g. HTTP/2).
local STATUS_PHRASES = {
  [100] = "Continue",
  [101] = "Switching Protocols",
  [200] = "OK",
  [201] = "Created",
  [202] = "Accepted",
  [204] = "No Content",
  [206] = "Partial Content",
  [301] = "Moved Permanently",
  [302] = "Found",
  [304] = "Not Modified",
  [307] = "Temporary Redirect",
  [308] = "Permanent Redirect",
  [400] = "Bad Request",
  [401] = "Unauthorized",
  [403] = "Forbidden",
  [404] = "Not Found",
  [405] = "Method Not Allowed",
  [408] = "Request Timeout",
  [409] = "Conflict",
  [410] = "Gone",
  [415] = "Unsupported Media Type",
  [422] = "Unprocessable Entity",
  [429] = "Too Many Requests",
  [500] = "Internal Server Error",
  [502] = "Bad Gateway",
  [503] = "Service Unavailable",
  [504] = "Gateway Timeout",
}

--- Format status text (e.g., "200 OK" / "200" for HTTP, "gRPC OK (0)" / "gRPC NOT_FOUND (5)" for gRPC).
---@param resp table
---@param compact? boolean
---@return string
function M.format_status(resp, compact)
  if Grpc.is_grpc(resp) then
    if resp.stream and resp.stream.state == "open" then
      return "gRPC STREAMING"
    end
    if resp.stream and resp.stream.state ~= "closed" and resp.grpc_status == nil then
      return resp.stream.state == "cancelled" and "gRPC CANCELLED" or "gRPC INTERRUPTED"
    end
    local code = resp.grpc_status ~= nil and resp.grpc_status or resp.status
    local name = (type(resp.grpc_status_name) == "string" and resp.grpc_status_name ~= "" and resp.grpc_status_name)
      or (code ~= nil and Grpc.code_name(code))
      or resp.status_text
      or "UNKNOWN"
    return Grpc.format_status(code, name)
  end

  local status = tonumber(resp and resp.status) or 0
  if status == 0 then
    return "ERR"
  end
  if compact then
    return tostring(status)
  end
  local text = resp and resp.status_text or ""
  if text == "" then
    text = STATUS_PHRASES[status] or ""
  end
  if text ~= "" then
    return string.format("%d %s", status, text)
  end
  return tostring(status)
end

--- Redact embedded credentials and sensitive query parameter values in a URL.
---@param url? string
---@return string
function M.sanitize_url(url)
  if not url or url == "" then return "" end

  -- Redact userinfo credentials: scheme://user:pass@host -> scheme://***@host
  local sanitized = url:gsub("^([a-zA-Z][a-zA-Z0-9%+%.%-]*://)([^/@%s]+)@", "%1***@")

  -- Redact sensitive query parameter values
  local base, query = sanitized:match("^([^%?]+)%?(.*)$")
  if not query then
    return sanitized
  end

  local fragment = ""
  local q_main, frag = query:match("^([^#]*)#(.*)$")
  if frag then
    query = q_main
    fragment = "#" .. frag
  end

  local parts = {}
  for pair in (query .. "&"):gmatch("([^&]*)&") do
    if pair ~= "" then
      local k, v = pair:match("^([^=]+)=(.*)$")
      if k and v then
        local lk = k:lower()
        if SENSITIVE_QUERY_KEYS[lk] or require("nuntio.sensitive").is_sensitive_name(k) then
          table.insert(parts, k .. "=***")
        else
          table.insert(parts, pair)
        end
      else
        table.insert(parts, pair)
      end
    end
  end

  return base .. "?" .. table.concat(parts, "&") .. fragment
end

--- Extract display endpoint (path + sanitized query, or full sanitized URL if no path).
---@param url? string
---@return string
function M.format_endpoint(url)
  local clean = M.sanitize_url(url)
  if clean == "" then return "" end
  local path = clean:match("^https?://[^/]+(/.*)$")
  if path and path ~= "" then
    return path
  end
  return clean
end

--- Escape '%' characters for safe inclusion in Neovim statusline/winbar expressions.
---@param str? string
---@return string
function M.escape_statusline(str)
  if not str then return "" end
  return (tostring(str):gsub("%%", "%%%%"))
end

--- Measure rendered terminal display-cell width of a statusline/winbar string,
--- ignoring Neovim format directives (%#Group#, %*, %@fn@, %X, %=).
---@param str? string
---@return integer
function M.display_width(str)
  if not str or str == "" then return 0 end
  local stripped = str
    :gsub("%%#[^#]*#", "")
    :gsub("%%@[^@]*@", "")
    :gsub("%%X", "")
    :gsub("%%%*", "")
    :gsub("%%=", "")
    :gsub("%%%%", "%%")
  return vim.fn.strdisplaywidth(stripped)
end

--- Truncate a UTF-8 string to fit within `max_cells` terminal display cells.
---@param str? string
---@param max_cells integer
---@param mode? "end"|"middle"
---@return string
function M.truncate_display(str, max_cells, mode)
  str = str or ""
  if max_cells <= 0 then return "" end
  if vim.fn.strdisplaywidth(str) <= max_cells then
    return str
  end

  local ellipsis = M.symbol("ellipsis")
  local ell_w = vim.fn.strdisplaywidth(ellipsis)
  if max_cells <= ell_w then
    return vim.fn.strcharpart(ellipsis, 0, max_cells)
  end

  local chars = vim.fn.strchars(str)

  if mode == "middle" and max_cells >= ell_w + 4 then
    local budget = max_cells - ell_w
    local left_budget = math.ceil(budget * 0.55)
    local right_budget = budget - left_budget

    local left_part = ""
    for i = 0, chars - 1 do
      local ch = vim.fn.strcharpart(str, i, 1)
      if vim.fn.strdisplaywidth(left_part .. ch) > left_budget then
        break
      end
      left_part = left_part .. ch
    end

    local right_part = ""
    for i = chars - 1, 0, -1 do
      local ch = vim.fn.strcharpart(str, i, 1)
      if vim.fn.strdisplaywidth(ch .. right_part) > right_budget then
        break
      end
      right_part = ch .. right_part
    end

    return left_part .. ellipsis .. right_part
  end

  local budget = max_cells - ell_w
  local out = ""
  for i = 0, chars - 1 do
    local ch = vim.fn.strcharpart(str, i, 1)
    if vim.fn.strdisplaywidth(out .. ch) > budget then
      break
    end
    out = out .. ch
  end
  return out .. ellipsis
end

--- Derive a clean, human-readable display label for a response's originating request.
---@param resp? table
---@return string
function M.request_title(resp)
  if not resp then return "" end
  local ref = resp.request_ref
  if ref then
    if ref.display_name and ref.display_name ~= "" then
      return ref.display_name
    end
    if ref.heading and ref.heading ~= "" then
      return ref.heading
    end
    if ref.explicit_name and ref.explicit_name ~= "" then
      return ref.explicit_name
    end
  end
  if resp.name and resp.name ~= "" then
    return resp.name
  end
  local method = (resp.method or "GET"):upper()
  local endpoint = M.format_endpoint(resp.url)
  if endpoint ~= "" then
    return method .. " " .. endpoint
  end
  return method .. " (unnamed request)"
end

--- Detect whether a response body appears to contain binary (non-text) data.
---@param body? string
---@param headers? table<string, string>
---@return boolean is_binary, string|nil content_type
function M.is_binary(body, headers)
  local ct = nil
  for k, v in pairs(headers or {}) do
    if k:lower() == "content-type" then
      ct = v:lower()
      break
    end
  end

  if ct then
    if ct:match("^image/") or ct:match("^audio/") or ct:match("^video/")
      or ct:match("^application/octet%-stream")
      or ct:match("^application/pdf")
      or ct:match("^application/zip")
      or ct:match("^application/gzip")
      or ct:match("^application/x%-gzip")
      or ct:match("^application/wasm")
      or ct:match("^font/")
    then
      return true, ct:match("^([^;]+)")
    end
  end

  if type(body) ~= "string" or body == "" then
    return false, ct
  end

  local sample = body:sub(1, 4096)
  if sample:find("\0", 1, true) then
    return true, ct and ct:match("^([^;]+)") or "application/octet-stream"
  end

  local ctrl = 0
  for i = 1, #sample do
    local b = sample:byte(i)
    if b < 9 or (b > 13 and b < 32) then
      ctrl = ctrl + 1
    end
  end
  if #sample >= 32 and (ctrl / #sample) > 0.15 then
    return true, ct and ct:match("^([^;]+)") or "application/octet-stream"
  end

  return false, ct
end

return M
