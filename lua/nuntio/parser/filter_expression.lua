local JsonPath = require("nuntio.parser.jsonpath")

local M = {}

local jq_builtins = {
  empty = true,
  length = true,
  keys = true,
  values = true,
  has = true,
  contains = true,
  sort = true,
  unique = true,
  first = true,
  last = true,
  reverse = true,
  type = true,
  tonumber = true,
  tostring = true,
}

local function has_jq_syntax(text)
  local quote, escaped = nil, false
  local i = 1
  while i <= #text do
    local ch = text:sub(i, i)
    if escaped then
      escaped = false
    elseif ch == "\\" and quote then
      escaped = true
    elseif quote then
      if ch == quote then quote = nil end
    elseif ch == "'" or ch == '"' then
      quote = ch
    elseif ch == "|" or ch == "{" or ch == "(" then
      return true
    elseif ch == "[" and text:sub(i + 1, i + 1) == "]" then
      return true
    elseif ch == "*" and text:sub(i - 1, i - 1) == "[" and text:sub(i + 1, i + 1) == "]" then
      -- A native JSONPath wildcard is not jq multiplication.
    elseif ch == "=" or ch == "+" or ch == "*" or ch == "/" then
      return true
    elseif (ch == "!" or ch == "<" or ch == ">") and text:sub(i + 1, i + 1) == "=" then
      return true
    end
    i = i + 1
  end
  return false
end

--- Classify a filter expression consistently across completion, preview, and apply.
---@param expression string
---@return "empty"|"jsonpath"|"jq"|"invalid"
function M.classify(expression)
  local query = vim.trim(expression or "")
  if query == "" then return "empty" end
  if query:sub(1, 1) == "$" then
    local _, status = JsonPath.parse(query)
    if status == "complete" or status == "incomplete" then return "jsonpath" end
    return "invalid"
  end
  if has_jq_syntax(query) then return "jq" end
  if jq_builtins[query] or query:match("^[%a_][%w_]*%s*%(") then return "jq" end
  if query == "true" or query == "false" or query == "null"
    or query:match("^-?%d+%.?%d*$")
    or (query:sub(1, 1) == '"' and query:sub(-1) == '"')
  then
    return "jq"
  end
  if query:sub(1, 1) == "$" or query:sub(1, 1) == "." then
    local _, status = JsonPath.parse(query)
    if status == "complete" or status == "incomplete" then return "jsonpath" end
  end
  return "invalid"
end

return M
