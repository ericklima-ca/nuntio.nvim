local M = {}

local function find_bracket_end(path, start)
  local quote, escaped = nil, false
  for pos = start + 1, #path do
    local ch = path:sub(pos, pos)
    if escaped then
      escaped = false
    elseif ch == "\\" then
      escaped = true
    elseif quote then
      if ch == quote then quote = nil end
    elseif ch == "'" or ch == '"' then
      quote = ch
    elseif ch == "]" then
      return pos
    end
  end
  return nil
end

local function unescape_quoted_key(value)
  local result, pos = {}, 1
  while pos <= #value do
    local ch = value:sub(pos, pos)
    if ch == "\\" and pos < #value then
      pos = pos + 1
      result[#result + 1] = value:sub(pos, pos)
    else
      result[#result + 1] = ch
    end
    pos = pos + 1
  end
  return table.concat(result)
end

--- Decode either a single JSON document or newline-delimited JSON (NDJSON, 2+ JSON lines)
--- into a Lua value. Single JSON documents retain their exact shape; NDJSON responses
--- (such as server-streaming gRPC bodies) decode to a 1-indexed Lua list of decoded messages.
---@param data any
---@return any value, string|nil err
function M.decode_json_or_ndjson(data)
  if type(data) ~= "string" then return data, nil end
  local trimmed = vim.trim(data)
  if trimmed == "" then return nil, "invalid" end
  local ok, value = pcall(vim.json.decode, trimmed)
  if ok then return value, nil end

  local items = {}
  for line in trimmed:gmatch("[^\r\n]+") do
    local lt = vim.trim(line)
    if lt ~= "" then
      local lok, lval = pcall(vim.json.decode, lt)
      if not lok then
        return nil, "invalid"
      end
      items[#items + 1] = lval
    end
  end
  if #items >= 2 then
    return items, nil
  end
  return nil, "invalid"
end

local function decode(data)
  return M.decode_json_or_ndjson(data)
end

local function parse_path(path)
  path = vim.trim(path or "")
  if path == "" or path == "$" then return {}, "complete" end

  local pos = 1
  if path:sub(1, 1) == "$" then
    pos = 2
    if path:sub(pos, pos) == "." then
      pos = pos + 1
      if pos > #path then return nil, "incomplete" end
    elseif path:sub(pos, pos) ~= "[" and pos <= #path then
      return nil, "invalid"
    end

  elseif path:sub(1, 1) == "." then
    pos = 2
    if pos > #path then return nil, "incomplete" end
  end

  local tokens = {}
  while pos <= #path do
    local ch = path:sub(pos, pos)
    if ch == "." then
      pos = pos + 1
      if pos > #path then return nil, "incomplete" end
      local key = path:match("^([%w_%-]+)", pos)
      if not key then return nil, path:sub(pos, pos + 1) == ".." and "unsupported" or "invalid" end
      tokens[#tokens + 1] = { kind = "key", value = key }
      pos = pos + #key
    elseif ch == "[" then
      local next_ch = path:sub(pos + 1, pos + 1)
      if next_ch == "" then return nil, "incomplete" end
      if next_ch == "'" or next_ch == '"' then
        local quote, cursor, pieces = next_ch, pos + 2, {}
        local closed = false
        while cursor <= #path do
          local current = path:sub(cursor, cursor)
          if current == "\\" then
            local escaped = path:sub(cursor + 1, cursor + 1)
            if escaped == "" then return nil, "incomplete" end
            if escaped == quote or escaped == "\\" or escaped == "'" or escaped == '"' then
              pieces[#pieces + 1] = escaped
            else
              pieces[#pieces + 1] = "\\" .. escaped
            end
            cursor = cursor + 2
          elseif current == quote then
            closed = true
            break
          else
            pieces[#pieces + 1] = current
            cursor = cursor + 1
          end
        end
        if not closed then return nil, "incomplete" end
        cursor = cursor + 1
        if path:sub(cursor, cursor) ~= "]" then
          return nil, cursor > #path and "incomplete" or "invalid"
        end
        tokens[#tokens + 1] = { kind = "key", value = table.concat(pieces) }
        pos = cursor + 1
      else
        local close = find_bracket_end(path, pos)
        if not close then return nil, "incomplete" end
        local content = path:sub(pos + 1, close - 1)
        if content == "*" then
          tokens[#tokens + 1] = { kind = "wildcard" }
        elseif content:match("^%d+$") then
          tokens[#tokens + 1] = { kind = "index", value = tonumber(content) }
        elseif (content:sub(1, 1) == "'" and content:sub(-1) == "'")
          or (content:sub(1, 1) == '"' and content:sub(-1) == '"')
        then
          tokens[#tokens + 1] = { kind = "key", value = unescape_quoted_key(content:sub(2, -2)) }
        elseif content == "" then
          return nil, "incomplete"
        elseif content:find("?", 1, true) or content:find(":", 1, true) then
          return nil, "unsupported"
        else
          return nil, "invalid"
        end
        pos = close + 1
      end
    else
      local key = path:match("^([%w_%-]+)", pos)
      if not key then
        return nil, path:sub(pos, pos + 1) == ".." and "unsupported" or "invalid"
      end
      tokens[#tokens + 1] = { kind = "key", value = key }
      pos = pos + #key
    end
  end
  return tokens, "complete"
end

--- Parse a JSONPath expression without evaluating it.
---@param path string
---@return table|nil tokens
---@return "complete"|"incomplete"|"invalid"|"unsupported" status
function M.parse(path)
  return parse_path(path)
end

--- Evaluate against an already decoded JSON value.
---@param target any
---@param path string
---@return { status: "matched"|"no_matches"|"incomplete"|"invalid"|"unsupported", value?: any }
function M.evaluate_value(target, path)
  local tokens, path_status = parse_path(path)
  if not tokens then return { status = path_status } end

  local values = { target }
  local projected = false
  for _, token in ipairs(tokens) do
    local next_values = {}
    if token.kind == "wildcard" then projected = true end
    for _, value in ipairs(values) do
      if type(value) == "table" then
        if token.kind == "key" then
          local child = value[token.value]
          if child ~= nil then next_values[#next_values + 1] = child end
        elseif token.kind == "index" then
          local child = value[token.value + 1]
          if child ~= nil then next_values[#next_values + 1] = child end
        elseif token.kind == "wildcard" then
          if vim.islist(value) then
            for _, child in ipairs(value) do next_values[#next_values + 1] = child end
          else
            local keys = vim.tbl_keys(value)
            table.sort(keys, function(a, b) return tostring(a) < tostring(b) end)
            for _, key in ipairs(keys) do next_values[#next_values + 1] = value[key] end
          end
        end
      end
    end
    values = next_values
    if #values == 0 then return { status = "no_matches" } end
  end

  if projected then return { status = "matched", value = values } end
  return { status = "matched", value = values[1] }
end

--- Evaluate supported JSONPath syntax against a raw JSON string or decoded non-string value.
--- Wildcards project in source order and array indices are zero-based.
---@param data any
---@param path string
---@return table
function M.evaluate(data, path)
  local target, decode_err = decode(data)
  if decode_err then return { status = decode_err } end
  return M.evaluate_value(target, path)
end

--- Extract a JSON value, preserving the historical nil-on-failure API.
---@param data table|string
---@param path string
---@return any|nil
function M.extract(data, path)
  local result = M.evaluate(data, path)
  if result.status == "matched" then return result.value end
  return nil
end

return M
