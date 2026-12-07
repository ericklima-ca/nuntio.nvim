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

return M
