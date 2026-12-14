--- Shared detection of sensitive names and values.
---
--- Single source of truth for masking and suppression across the LSP
--- (assertion, chaining and usage-based completion), the jq/JSONPath filter
--- completion engine, assertion generation, and URL sanitizing.

local M = {}

--- Substrings that mark a name as sensitive once separators are removed
--- (`api_key`, `api-key`, `apiKey` and `api%5Fkey` all normalize to `apikey`).
local SUBSTRINGS = {
  "token", "secret", "password", "passwd", "passphrase", "apikey", "privatekey",
  "accesskey", "clientsecret", "authorization", "authheader", "cookie", "session",
  "jwt", "bearer", "credential", "signature", "csrf", "xsrf",
}

--- Short markers that are only sensitive as a whole word (`pin`, not `shipping`).
local WORDS = { pwd = true, pin = true, otp = true, sid = true, auth = true, key = true, sig = true }

--- Decode `%XX` escapes (and `+`) so encoded names cannot bypass detection.
---@param s string
---@return string
function M.percent_decode(s)
  return ((s or ""):gsub("+", " "):gsub("%%(%x%x)", function(hex) return string.char(tonumber(hex, 16)) end))
end

--- Whether a key, header, parameter or variable name looks sensitive.
---@param name? string
---@return boolean
function M.is_sensitive_name(name)
  if not name or name == "" then return false end
  local decoded = M.percent_decode(tostring(name))
  -- Split camelCase before lowering so `apiKey` and `sessionId` yield words
  local spaced = decoded:gsub("(%l)(%u)", "%1 %2")
  local lower = spaced:lower()
  local compact = lower:gsub("[^%w]", "")
  for _, needle in ipairs(SUBSTRINGS) do
    if compact:find(needle, 1, true) then return true end
  end
  for word in lower:gmatch("%w+") do
    if WORDS[word] then return true end
  end
  return false
end

--- Whether any key along a JSONPath (`$.data.session.value`, `$['api key']`)
--- is sensitive.
---@param path? string
---@return boolean
function M.is_sensitive_path(path)
  if not path or path == "" then return false end
  for key in path:gmatch("[%.]([^%.%[%]]+)") do
    if M.is_sensitive_name(key) then return true end
  end
  for key in path:gmatch("%[%s*['\"](.-)['\"]%s*%]") do
    if M.is_sensitive_name(key) then return true end
  end
  return false
end

--- Whether a parsed JSON node, or any of its ancestors, has a sensitive key.
---@param node? table NuntioJsonNode
---@return boolean
function M.is_sensitive_node(node)
  local current = node
  while current do
    if M.is_sensitive_name(current.key) or M.is_sensitive_name(current.source_key) then return true end
    current = current.parent
  end
  return false
end

local AUTH_SCHEMES = {
  bearer = true, basic = true, digest = true, token = true, apikey = true,
  negotiate = true, hoba = true, mutual = true, ["aws4-hmac-sha256"] = true,
}

--- A `{{...}}` body that is a plain variable/reference expression.
local function valid_template_body(body)
  local inner = vim.trim(body)
  if inner == "" then return false end
  -- Variables, dynamic variables, and request references (`name.response.body.$.a[0]`)
  return inner:match("^%$?[%w_%-]+[%w_%-%.%$%[%]'\"]*$") ~= nil
end

--- Whether a value consists only of complete templates, optionally preceded by
--- an authentication scheme (`Bearer {{token}}`). Any literal characters beyond
--- that, even mixed with templates, make the value unsafe.
---@param value string
---@return boolean
function M.is_template_only(value)
  if not value or value == "" then return false end
  local saw_template = false
  local valid = true
  local rest = value:gsub("{{(.-)}}", function(body)
    saw_template = true
    if not valid_template_body(body) then valid = false end
    return " "
  end)
  if not saw_template or not valid then return false end
  if rest:find("{", 1, true) or rest:find("}", 1, true) then return false end
  local words = {}
  for word in rest:gmatch("%S+") do words[#words + 1] = word end
  if #words == 0 then return true end
  return #words == 1 and AUTH_SCHEMES[words[1]:lower()] == true and rest:match("^%s*%S+%s+$") ~= nil
end

--- Whether a literal value looks like a credential regardless of its name
--- (JWTs, `Bearer <literal>`, `Basic <literal>`).
---@param value string
---@return boolean
function M.looks_like_credential(value)
  if not value then return false end
  local v = vim.trim(value)
  if v:match("eyJ[%w_%-]+%.[%w_%-]+%.[%w_%-]+") then return true end
  local scheme, rest = v:match("^(%a[%w%-]*)%s+(%S.*)$")
  if scheme and AUTH_SCHEMES[scheme:lower()] and not rest:find("{{", 1, true) then return true end
  return false
end

--- Whether a value learned from usage may be offered for `name`.
---@param name string
---@param value? string
---@return boolean
function M.is_safe_usage_value(name, value)
  if value == nil or value == "" then return false end
  if M.is_sensitive_name(name) then return M.is_template_only(value) end
  if value:find("{{", 1, true) then
    -- Templated values must be fully valid; literals mixed in are judged below
    local literal_part = value:gsub("{{.-}}", "")
    return not M.looks_like_credential(literal_part)
  end
  return not M.looks_like_credential(value)
end

--- Expand a list of secret values with base64-encoded and decoded variants for binary metadata.
---@param secret_values? string[]
---@return string[]
local function expand_secrets(secret_values)
  local list = {}
  local seen = {}
  local function add(s)
    if type(s) == "string" and #s >= 3 and not seen[s] then
      seen[s] = true
      list[#list + 1] = s
    end
  end
  for _, raw in ipairs(secret_values or {}) do
    if type(raw) == "string" and #raw >= 3 then
      add(raw)
      local ok_enc, encoded = pcall(vim.base64.encode, raw)
      if ok_enc and type(encoded) == "string" then
        add(encoded)
        local unpadded = encoded:gsub("=+$", "")
        add(unpadded)
      end
      if raw:match("^[A-Za-z0-9+/]+=*$") and #raw >= 4 then
        local padded = raw
        local rem = #padded % 4
        if rem == 2 then padded = padded .. "=="
        elseif rem == 3 then padded = padded .. "=" end
        if #padded % 4 == 0 then
          local ok_dec, decoded = pcall(vim.base64.decode, padded)
          if ok_dec and type(decoded) == "string" and #decoded >= 3 then
            add(decoded)
          end
        end
      end
    end
  end
  table.sort(list, function(a, b) return #a > #b end)
  return list
end

--- Scrub known secret values and credential-like literals from text for safe display/diagnostics.
---@param text? string
---@param secret_values? string[]
---@return string
function M.redact_text(text, secret_values)
  local out = tostring(text or "")
  if out == "" then return out end
  for _, secret in ipairs(expand_secrets(secret_values)) do
    if out:find(secret, 1, true) then
      out = out:gsub(vim.pesc(secret), "<redacted>")
    end
  end
  -- Scrub heuristic JWTs
  out = out:gsub("eyJ[%w_%-]+%.[%w_%-]+%.[%w_%-]+", "<redacted>")
  -- Scrub Bearer/Basic/Token/ApiKey credentials
  out = out:gsub("([Bb]earer)%s+(%S+)", "%1 <redacted>")
  out = out:gsub("([Bb]asic)%s+(%S+)", "%1 <redacted>")
  return out
end

--- Redact a single response/request metadata value for safe presentation or persistence.
--- Preserves non-sensitive values while redacting sensitive names, credentials, and tracked secrets
--- (checking both encoded and decoded forms for `-bin` metadata).
---@param name string
---@param value? string
---@param secret_values? string[]
---@return string
function M.redact_metadata_value(name, value, secret_values)
  local v = tostring(value or "")
  if M.is_sensitive_name(name) or M.looks_like_credential(v) then
    return "<redacted>"
  end
  local expanded = (secret_values and #secret_values > 0) and expand_secrets(secret_values) or nil
  if expanded then
    for _, secret in ipairs(expanded) do
      if v:find(secret, 1, true) then
        return "<redacted>"
      end
    end
  end
  if type(name) == "string" and name:lower():sub(-4) == "-bin" and v ~= "" then
    for segment in (v .. ","):gmatch("([^,]*),") do
      local trimmed = vim.trim(segment)
      if trimmed ~= "" then
        local padded = trimmed
        local rem = #padded % 4
        if rem == 2 then padded = padded .. "=="
        elseif rem == 3 then padded = padded .. "=" end
        if #padded % 4 == 0 then
          local ok_dec, decoded = pcall(vim.base64.decode, padded)
          if ok_dec and type(decoded) == "string" then
            if M.looks_like_credential(decoded) then
              return "<redacted>"
            end
            if expanded then
              for _, secret in ipairs(expanded) do
                if decoded:find(secret, 1, true) then
                  return "<redacted>"
                end
              end
            end
          end
        end
      end
    end
  end
  return M.redact_text(v, nil)
end

--- Sanitize a server-provided gRPC status message for safe human-readable display.
--- Strips ANSI escape sequences and control characters, scrubs known secrets, and caps length.
---@param message? string
---@param secret_values? string[]
---@return string
function M.sanitize_grpc_message(message, secret_values)
  if type(message) ~= "string" or message == "" then
    return ""
  end
  -- Strip ANSI CSI sequences and OSC sequences (BEL-terminated and ST-terminated)
  local cleaned = message
    :gsub("\27%[[0-9;?]*[ -/]*[@-~]", "")
    :gsub("\27%][^\7\27]*\7", "")
    :gsub("\27%][^\7\27]*\27\\", "")
    :gsub("[\r\n\t]", " ")
    :gsub("[%z\1-\31\127]", "")
    :gsub("%s+", " ")
  cleaned = vim.trim(cleaned)
  cleaned = M.redact_text(cleaned, secret_values)
  if #cleaned > 512 then
    cleaned = cleaned:sub(1, 509) .. "..."
  end
  return cleaned
end

return M
