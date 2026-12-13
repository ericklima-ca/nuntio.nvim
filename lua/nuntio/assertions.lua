local Grpc = require("nuntio.grpc")
local JsonPath = require("nuntio.parser.jsonpath")
local Sensitive = require("nuntio.sensitive")

local M = {}

---@class NuntioAssertion
---@field raw string Original expression
---@field subject "status"|"header"|"body"|"duration"
---@field arg? string Header name or JSONPath
---@field op string
---@field expected any
---@field expected_raw? string

---@class NuntioAssertionResult
---@field expr string
---@field ok boolean
---@field actual? string Display form of the actual value
---@field expected? string Display form of the expected value
---@field message? string Failure reason or parse error

---@class NuntioAssertionSummary
---@field total integer
---@field passed integer
---@field failed integer
---@field results NuntioAssertionResult[]

--- Sentinel for a JSON `null` literal in expected values
M.NULL = setmetatable({}, { __tostring = function() return "null" end })

M.subjects = { "status", "header", "body", "duration" }

M.operators = { "==", "!=", ">=", "<=", ">", "<", "contains", "!contains", "matches", "exists", "!exists" }

local operator_set = {}
for _, op in ipairs(M.operators) do
  operator_set[op] = true
end

local unary_ops = { ["exists"] = true, ["!exists"] = true }

--- Split the next whitespace-delimited token, honoring single/double quotes
---@param s string
---@param pos integer
---@return string|nil token, integer next_pos
local function next_token(s, pos)
  pos = s:find("%S", pos)
  if not pos then return nil, #s + 1 end
  local ch = s:sub(pos, pos)
  if ch == '"' or ch == "'" then
    local close = s:find(ch, pos + 1, true)
    if close then
      return s:sub(pos, close), close + 1
    end
  end
  local stop = s:find("%s", pos) or (#s + 1)
  return s:sub(pos, stop - 1), stop
end

--- Convert a literal from an assertion into a typed Lua value
---@param raw string
---@return any
local function parse_literal(raw)
  local first, last = raw:sub(1, 1), raw:sub(-1)
  if #raw >= 2 and first == '"' and last == '"' then
    -- Double-quoted literals use JSON string escapes (`\"`, `\\`, `\n`, `\u00e7`).
    -- Text that is not a valid JSON string keeps the legacy verbatim meaning.
    local ok, decoded = pcall(vim.json.decode, raw)
    if ok and type(decoded) == "string" then return decoded end
    return raw:sub(2, -2)
  end
  if #raw >= 2 and first == "'" and last == "'" then
    return raw:sub(2, -2)
  end
  if raw == "true" then return true end
  if raw == "false" then return false end
  if raw == "null" then return M.NULL end
  local num = tonumber(raw)
  if num ~= nil then return num end
  return raw
end

local JSON_ESCAPES = { ['"'] = '\\"', ["\\"] = "\\\\", ["\n"] = "\\n", ["\r"] = "\\r", ["\t"] = "\\t", ["\b"] = "\\b", ["\f"] = "\\f" }

--- Encode a value as an assertion literal that `parse` reads back as the same
--- value. Strings become JSON-escaped double-quoted literals (UTF-8 kept as is,
--- `/` not escaped); numbers use the shortest round-tripping form.
---@param value any
---@return string|nil literal nil for tables and other non-scalar values
function M.encode_literal(value)
  local t = type(value)
  if value == nil or value == vim.NIL or value == M.NULL then return "null" end
  if t == "boolean" then return tostring(value) end
  if t == "number" then
    if value ~= value or value == math.huge or value == -math.huge then return nil end
    if value == math.floor(value) and math.abs(value) < 2 ^ 53 then
      return string.format("%d", value)
    end
    for _, precision in ipairs({ 15, 16, 17 }) do
      local text = string.format("%." .. precision .. "g", value)
      if tonumber(text) == value then return text end
    end
    return string.format("%.17g", value)
  end
  if t == "string" then
    local escaped = value:gsub('[%c"\\]', function(ch)
      return JSON_ESCAPES[ch] or string.format("\\u%04x", ch:byte())
    end)
    return '"' .. escaped .. '"'
  end
  return nil
end

--- Parse an assertion expression, e.g. `body $.id == 42`
---@param expr string
---@return NuntioAssertion|nil assertion, string|nil err
function M.parse(expr)
  expr = vim.trim(expr or "")
  if expr == "" then
    return nil, "empty assertion"
  end

  local subject, pos = next_token(expr, 1)
  subject = subject:lower()

  local arg
  if subject == "status" or subject == "duration" then
    -- no argument
  elseif subject == "header" then
    arg, pos = next_token(expr, pos)
    if not arg or operator_set[arg] then
      return nil, "missing header name (e.g. `header Content-Type contains json`)"
    end
  elseif subject == "body" then
    local tok, tok_end = next_token(expr, pos)
    if tok and not operator_set[tok] then
      arg, pos = tok, tok_end
    end
  else
    return nil, string.format("unknown subject '%s' (expected status, header, body or duration)", subject)
  end

  local op
  op, pos = next_token(expr, pos)
  if not op then
    return nil, "missing operator (" .. table.concat(M.operators, ", ") .. ")"
  end
  if not operator_set[op] then
    return nil, string.format("unknown operator '%s' (expected %s)", op, table.concat(M.operators, ", "))
  end

  local rest = vim.trim(expr:sub(pos))
  local assertion = { raw = expr, subject = subject, arg = arg, op = op }

  if unary_ops[op] then
    if rest ~= "" then
      return nil, string.format("operator '%s' takes no value", op)
    end
    return assertion
  end

  if rest == "" then
    return nil, string.format("missing expected value after '%s'", op)
  end

  assertion.expected_raw = rest
  if op == "contains" or op == "!contains" or op == "matches" then
    -- Substring/pattern operators always compare text
    local v = parse_literal(rest)
    assertion.expected = (type(v) == "string") and v or rest
  else
    assertion.expected = parse_literal(rest)
  end

  if op == "matches" and not pcall(string.find, "", assertion.expected) then
    return nil, string.format("invalid Lua pattern '%s'", assertion.expected)
  end

  return assertion
end

--- Parse and validate an assertion expression using protocol-aware rules.
--- Preserves HTTP parsing unchanged while validating gRPC status assertions.
---@param expr string
---@param protocol? "http"|"grpc"
---@return NuntioAssertion|nil assertion, string|nil err
function M.parse_for_protocol(expr, protocol)
  local a, err = M.parse(expr)
  if not a then
    return nil, err
  end
  if protocol == "grpc" and a.subject == "status" then
    local ok, grpc_err = Grpc.validate_status_assertion(a.op, a.expected)
    if not ok then
      return nil, grpc_err
    end
  end
  return a, nil
end

--- Render any value for display in results
---@param v any
---@return string
local function display(v)
  if v == nil then return "<missing>" end
  if v == vim.NIL or v == M.NULL then return "null" end
  if type(v) == "table" then
    local ok, encoded = pcall(vim.json.encode, v)
    return ok and encoded or vim.inspect(v)
  end
  if type(v) == "string" then return string.format("%q", v) end
  return tostring(v)
end

--- Plain text form of a value for string comparisons
---@param v any
---@return string|nil
local function as_text(v)
  if v == nil then return nil end
  if v == vim.NIL then return "null" end
  if type(v) == "table" then
    local ok, encoded = pcall(vim.json.encode, v)
    return ok and encoded or nil
  end
  return tostring(v)
end

--- Loose equality between an actual response value and a typed expected literal
---@param actual any
---@param expected any
---@return boolean
local function equals(actual, expected)
  if expected == M.NULL then
    return actual == vim.NIL
  end
  if actual == nil then
    return false
  end
  if type(expected) == "boolean" then
    return actual == expected
  end
  if type(expected) == "number" then
    return tonumber(actual) == expected
  end
  return as_text(actual) == expected
end

--- Resolve the actual value an assertion refers to
---@param a NuntioAssertion
---@param response NuntioStoredResponse
---@return any
local function resolve_actual(a, response)
  local is_grpc = Grpc.is_grpc(response)
  if a.subject == "status" then
    if is_grpc then
      local code = response.grpc_status ~= nil and response.grpc_status or response.status
      local name = (type(response.grpc_status_name) == "string" and response.grpc_status_name ~= "" and response.grpc_status_name)
        or (code ~= nil and Grpc.code_name(code))
        or response.status_text
        or "UNKNOWN"
      if ((a.op == "==" or a.op == "!=") and type(a.expected) == "string")
        or a.op == "contains" or a.op == "!contains" or a.op == "matches"
      then
        return name
      end
      return code
    end
    return response.status
  elseif a.subject == "duration" then
    return response.time
  elseif a.subject == "header" then
    if is_grpc then
      return Grpc.lookup_metadata(response, a.arg)
    end
    local want = a.arg:lower()
    for k, v in pairs(response.headers or {}) do
      if k:lower() == want then
        return v
      end
    end
    return nil
  end

  -- body
  local raw_body = response.raw_body or response.body or ""
  if not a.arg then
    return raw_body
  end
  local source = response.json
  if source == nil then
    source = raw_body
  end
  return JsonPath.extract(source, a.arg)
end

--- Evaluate a parsed assertion against a response
---@param a NuntioAssertion
---@param response NuntioStoredResponse
---@return boolean ok, any actual, string|nil message
function M.evaluate(a, response)
  if Grpc.is_grpc(response) and a.subject == "status" then
    local valid, grpc_err = Grpc.validate_status_assertion(a.op, a.expected)
    if not valid then
      return false, resolve_actual(a, response), grpc_err
    end
  end

  local actual = resolve_actual(a, response)
  local op = a.op

  if op == "exists" then
    return actual ~= nil, actual, actual == nil and "value does not exist" or nil
  elseif op == "!exists" then
    return actual == nil, actual, actual ~= nil and "value exists" or nil
  end

  if actual == nil then
    return false, actual, "value does not exist"
  end

  if op == "==" then
    return equals(actual, a.expected), actual
  elseif op == "!=" then
    return not equals(actual, a.expected), actual
  elseif op == ">" or op == "<" or op == ">=" or op == "<=" then
    local x, y = tonumber(actual), tonumber(a.expected)
    if x == nil or y == nil then
      return false, actual, "operands are not numeric"
    end
    if op == ">" then return x > y, actual end
    if op == "<" then return x < y, actual end
    if op == ">=" then return x >= y, actual end
    return x <= y, actual
  elseif op == "contains" or op == "!contains" then
    local found
    if type(actual) == "table" and vim.islist(actual) then
      found = false
      for _, item in ipairs(actual) do
        if equals(item, parse_literal(a.expected_raw)) then
          found = true
          break
        end
      end
    else
      found = (as_text(actual) or ""):find(a.expected, 1, true) ~= nil
    end
    if op == "contains" then return found, actual end
    return not found, actual
  elseif op == "matches" then
    local ok, res = pcall(string.find, as_text(actual) or "", a.expected)
    if not ok then
      return false, actual, "invalid Lua pattern: " .. tostring(res)
    end
    return res ~= nil, actual
  end

  return false, actual, "unsupported operator " .. op
end

local function subject_is_sensitive(a)
  if not a then return false end
  if a.subject == "header" and a.arg then
    return Sensitive.is_sensitive_name(a.arg)
  end
  if a.subject == "body" and a.arg then
    return Sensitive.is_sensitive_path(a.arg)
  end
  return false
end

local function sanitize_display_value(disp, a, secret_values)
  if disp == nil or disp == "<missing>" then
    return disp
  end
  if subject_is_sensitive(a) then
    return "<redacted>"
  end
  local unquoted = disp:match('^"(.*)"$') or disp
  if a and a.subject == "header" and a.arg then
    if Sensitive.redact_metadata_value(a.arg, unquoted, secret_values) == "<redacted>" then
      return "<redacted>"
    end
  end
  if Sensitive.looks_like_credential(unquoted) then
    return "<redacted>"
  end
  return Sensitive.redact_text(disp, secret_values)
end

local function sanitize_expr(raw_expr, a, secret_values)
  local safe = Sensitive.redact_text(raw_expr, secret_values)
  if subject_is_sensitive(a) and a.expected_raw and a.expected_raw ~= "" and a.expected_raw ~= "<redacted>" then
    safe = safe:gsub(vim.pesc(a.expected_raw), "<redacted>")
  end
  return safe
end

--- Parse and evaluate a list of assertion expressions
---@param exprs string[]
---@param response NuntioStoredResponse
---@return NuntioAssertionSummary
function M.run(exprs, response)
  local summary = { total = 0, passed = 0, failed = 0, results = {} }
  local protocol = Grpc.is_grpc(response) and "grpc" or "http"
  local secrets = response and response.secret_values or nil

  for _, expr in ipairs(exprs or {}) do
    local result
    local a, err = M.parse_for_protocol(expr, protocol)
    if not a then
      result = {
        expr = Sensitive.redact_text(vim.trim(expr or ""), secrets),
        ok = false,
        message = Sensitive.redact_text("syntax error: " .. err, secrets),
      }
    else
      local ok, actual, message = M.evaluate(a, response)
      result = {
        expr = sanitize_expr(a.raw, a, secrets),
        ok = ok,
        actual = sanitize_display_value(display(actual), a, secrets),
        expected = a.expected ~= nil and sanitize_display_value(display(a.expected), a, secrets) or nil,
        message = message and Sensitive.redact_text(message, secrets) or nil,
      }
    end

    summary.total = summary.total + 1
    if result.ok then
      summary.passed = summary.passed + 1
    else
      summary.failed = summary.failed + 1
    end
    table.insert(summary.results, result)
  end

  return summary
end

return M
