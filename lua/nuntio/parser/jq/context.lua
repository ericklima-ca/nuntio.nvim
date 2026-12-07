local Tokenizer = require("nuntio.parser.jq.tokenizer")
local functions = require("nuntio.parser.jq.functions")

local M = {}
local opens = { ["("] = ")", ["{"] = "}", ["["] = "]" }
local closes = { [")"] = true, ["}"] = true, ["]"] = true }
local MAX_DEPTH = 64

local function significant(text)
  local all, err = Tokenizer.tokenize(text)
  if not all then return nil, err end
  local tokens = {}
  for _, token in ipairs(all) do
    if token.kind ~= "space" and token.kind ~= "comment" then tokens[#tokens + 1] = token end
  end
  return tokens
end

-- Find separators at this level, while rejecting mismatched or excessively deep scopes.
local function scan(t, a, b, wanted)
  local stack, found = {}, {}
  for i = a, b do
    local s = t[i].text
    if opens[s] then
      stack[#stack + 1] = opens[s]
      if #stack > MAX_DEPTH then return nil end
    elseif closes[s] then
      if stack[#stack] ~= s then return nil end
      stack[#stack] = nil
    elseif #stack == 0 and wanted[s] then
      found[#found + 1] = i
    end
  end
  return found, stack
end

local function concat(t, a, b)
  local parts = {}
  for i = a, b do parts[#parts + 1] = t[i].text end
  return table.concat(parts)
end

local function array(children, positions_unknown)
  return { kind = "array", children = children, raw = "", path = nil, positions_unknown = positions_unknown }
end

local function copy_key(node, key)
  local copy = {}
  for k, v in pairs(node) do copy[k] = v end
  copy.source_key = node.source_key or node.key
  copy.key = key
  return copy
end

local function parts(t, a, b)
  local separators, stack = scan(t, a, b, { [","] = true })
  if not separators or #stack > 0 then return nil end
  local result, first = {}, a
  for _, pos in ipairs(separators) do
    result[#result + 1] = { first, pos - 1 }
    first = pos + 1
  end
  result[#result + 1] = { first, b }
  return result
end

local function path_tokens(t, a, b, parse_path)
  for i = a, b do
    local token = t[i]
    if token.text == "-" or token.kind == "unfinished_string" or token.kind == "comment" then return nil end
    if token.kind == "identifier" then
      if not token.text:match("^[%a_][%w_]*$") or i == a or t[i - 1].text ~= "." then return nil end
    elseif token.kind == "number" and i > a and t[i - 1].kind == "number" then
      return nil
    end
  end
  return parse_path(concat(t, a, b), "jq")
end

local function argument_nodes(name, nodes, resolve, max_samples)
  local spec = functions[name]
  if not spec then return nil end
  if spec.argument == "identity" then return nodes end
  if spec.argument == "elements" then
    for _, node in ipairs(nodes) do if node.kind ~= "array" then return nil end end
  else
    for _, node in ipairs(nodes) do
      if node.kind ~= "array" and node.kind ~= "object" then return nil end
    end
  end
  return resolve(nil, { { kind = "wildcard" } }, max_samples, nodes)
end

local function generator_overload(tokens, open_start)
  local depth, active = 0, false
  for _, token in ipairs(tokens) do
    if token.start == open_start then active = true end
    if active then
      local text = token.text
      if opens[text] then depth = depth + 1
      elseif closes[text] then
        depth = depth - 1
        if depth == 0 then return false end
      elseif depth == 1 and text == ";" then
        return true
      end
    end
  end
  return false
end

-- The second return value indicates exactly one output per input, not its value.
local infer
infer = function(t, a, b, nodes, api, depth)
  if depth > MAX_DEPTH or a > b or not nodes then return nil end
  api.work = (api.work or 0) + #nodes + 1
  if api.work > 10000 then return nil end
  local separators, stack = scan(t, a, b, { ["|"] = true })
  if not separators or #stack > 0 then return nil end
  if #separators > 0 then
    local start, single = a, true
    for _, pos in ipairs(separators) do
      local stage_single
      nodes, stage_single = infer(t, start, pos - 1, nodes, api, depth + 1)
      if not nodes then return nil end
      single = single and stage_single
      start = pos + 1
    end
    local output, stage_single = infer(t, start, b, nodes, api, depth + 1)
    if not output then return nil end
    return output, single and stage_single
  end
  if t[a].text == "(" and t[b].text == ")" then
    return infer(t, a + 1, b - 1, nodes, api, depth + 1)
  end
  if t[a].text == "." then
    local path = path_tokens(t, a, b, api.parse_path)
    if not path then return nil end
    local single = true
    for _, token in ipairs(path) do
      if token.kind == "wildcard" then single = false end
    end
    local output = api.resolve(nil, path, api.max_samples, nodes)
    if #output ~= #nodes then single = false end
    return output, single
  end
  if t[a].text == "{" and t[b].text == "}" then
    local entries = parts(t, a + 1, b - 1)
    if not entries then return nil end
    local objects = {}
    for _, input in ipairs(nodes) do
      local children = {}
      for _, entry in ipairs(entries) do
        local x, y = entry[1], entry[2]
        if x <= y then
          local colon, nested = scan(t, x, y, { [":"] = true })
          if not colon or #nested > 0 or #colon > 1 then return nil end
          local key, values, single
          if #colon == 0 and x == y and t[x].kind == "identifier" then
            key = t[x].text
            values = api.resolve(nil, { { kind = "key", value = key } }, api.max_samples, { input })
            single = #values == 1
          elseif #colon == 1 and colon[1] == x + 1 then
            if t[x].kind == "identifier" then key = t[x].text
            elseif t[x].kind == "string" then
              local ok, decoded = pcall(vim.json.decode, t[x].text)
              if ok then key = decoded end
            end
            if not key then return nil end
            values, single = infer(t, colon[1] + 1, y, { input }, api, depth + 1)
          else
            return nil
          end
          if not values or not single or #values ~= 1 then return nil end
          children[#children + 1] = copy_key(values[1], key)
        end
      end
      objects[#objects + 1] = { kind = "object", children = children, raw = "", path = nil }
    end
    return objects, true
  end
  if t[a].kind == "identifier" and t[a + 1] and t[a + 1].text == "(" and t[b].text == ")" then
    local name = t[a].text
    if (name == "any" or name == "all") and generator_overload(api.full_tokens, t[a + 1].start) then
      return nil
    end
    local spec = functions[name]
    local arguments = parts(t, a + 2, b - 1)
    if not spec or not spec.output or not arguments or #arguments ~= 1 then return nil end
    local inputs = argument_nodes(name, nodes, api.resolve, api.max_samples)
    if not inputs then return nil end
    if spec.output == "filter" then return nodes, false end
    if spec.output == "unordered" then
      local outputs = {}
      for _, node in ipairs(nodes) do
        local copy = {}
        for key, value in pairs(node) do copy[key] = value end
        copy.positions_unknown = true
        outputs[#outputs + 1] = copy
      end
      return outputs, true
    end
    if spec.output == "elements" then return inputs, false end
    if spec.output == "groups" then return nil end
    local outputs = {}
    for _, input in ipairs(nodes) do
      local input_nodes = argument_nodes(name, { input }, api.resolve, api.max_samples)
      if not input_nodes then return nil end
      local mapped, positions_unknown = {}, input.positions_unknown
      for _, element in ipairs(input_nodes) do
        local values, single = infer(t, a + 2, b - 1, { element }, api, depth + 1)
        if not values then return nil end
        if not single or #values ~= 1 then positions_unknown = true end
        for _, value in ipairs(values) do mapped[#mapped + 1] = value end
      end
      outputs[#outputs + 1] = array(mapped, positions_unknown)
    end
    return outputs, true
  end
  return nil
end

local function analyse(t, a, b, nodes, api, depth)
  if depth > MAX_DEPTH or not nodes then return nil end
  local separators = scan(t, a, b, { ["|"] = true, ["|="] = true, ["="] = true })
  if not separators then return nil end
  if #separators > 0 then
    local start, original = a, nodes
    for index, pos in ipairs(separators) do
      local op = t[pos].text
      if op ~= "|" then
        if index < #separators or not path_tokens(t, start, pos - 1, api.parse_path) then return nil end
      end
      local output = infer(t, start, pos - 1, nodes, api, depth + 1)
      if not output then return nil end
      nodes = op == "=" and original or output
      if op == "|" then original = nodes end
      start = pos + 1
    end
    return analyse(t, start, b, nodes, api, depth + 1)
  end

  local operators = scan(t, a, b, {
    ["=="] = true, ["!="] = true, [">"] = true, ["<"] = true,
    [">="] = true, ["<="] = true, ["and"] = true, ["or"] = true,
  })
  if not operators then return nil end
  for index = #operators, 1, -1 do
    local pos = operators[index]
    if (t[pos].text ~= "and" and t[pos].text ~= "or")
      or (pos > a and t[pos - 1].text ~= ".")
    then
      return analyse(t, pos + 1, b, nodes, api, depth + 1)
    end
  end

  if a <= b and t[a].text == "{" then
    local commas, stack = scan(t, a + 1, b, { [","] = true, [":"] = true })
    if not commas then return nil end
    local entry, existing, colon = a + 1, {}, nil
    for _, pos in ipairs(commas) do
      if t[pos].text == "," then
        if not colon and pos == entry + 1 and t[entry].kind == "identifier" then
          existing[t[entry].text] = true
        end
        entry, colon = pos + 1, nil
      else
        colon = pos
      end
    end
    if colon then
      if colon == b then return { kind = "value_start", nodes = nodes, root = true } end
      return analyse(t, colon + 1, b, nodes, api, depth + 1)
    end
    if #stack > 0 then return nil end
    if entry > b or (entry == b and t[entry].kind == "identifier") then
      return { kind = "object_key", nodes = nodes, existing = existing }
    end
    return nil
  end

  if a <= b and t[a].text == "(" then
    if a == b then return { kind = "value_start", nodes = nodes, root = true } end
    return analyse(t, a + 1, b, nodes, api, depth + 1)
  end
  if a + 1 <= b and t[a].kind == "identifier" and t[a + 1].text == "(" then
    local name = t[a].text
    if (name == "any" or name == "all") and generator_overload(api.full_tokens, t[a + 1].start) then
      return nil
    end
    if name == "has" and a + 1 == b then
      return { kind = "key_argument", nodes = nodes }
    end
    if name == "getpath" and t[a + 2] and t[a + 2].text == "[" then
      local current, pos = nodes, a + 3
      while pos <= b do
        local token = t[pos]
        local path
        if token.kind == "string" then
          local ok, key = pcall(vim.json.decode, token.text)
          if not ok or type(key) ~= "string" then return nil end
          path = { kind = "key", value = key }
        elseif token.kind == "number" and token.text:match("^%d+$") then
          path = { kind = "index", value = tonumber(token.text) }
        else
          return nil
        end
        if not t[pos + 1] or t[pos + 1].text ~= "," then return nil end
        current = api.resolve(nil, { path }, api.max_samples, current)
        pos = pos + 2
      end
      return { kind = "key_argument", nodes = current }
    end
    local args = scan(t, a + 2, b, { [";"] = true, [","] = true })
    if not args or #args > 0 then return nil end
    local input, sample = argument_nodes(name, nodes, api.resolve, api.max_samples)
    if not input then return nil end
    if a + 1 == b then
      return { kind = "value_start", nodes = input, sample = sample, root = true }
    end
    local result = analyse(t, a + 2, b, input, api, depth + 1)
    if result and sample and sample.used and (not result.sample or not result.sample.used) then
      result.sample = sample
    end
    return result
  end
  if a <= b and t[a].text == "." then
    local last = t[b]
    if last.text == "[" then
      local parent = path_tokens(t, a, b - 1, api.parse_path)
      if not parent then return nil end
      local resolved, sample = api.resolve(nil, parent, api.max_samples, nodes)
      return { kind = "indices", nodes = resolved, sample = sample, bracket = last.start }
    end
    if last.text == "." then
      local parent
      if a == b then parent = {} else parent = path_tokens(t, a, b - 1, api.parse_path) end
      if not parent then return nil end
      local resolved, sample = api.resolve(nil, parent, api.max_samples, nodes)
      return { kind = "properties", nodes = resolved, sample = sample, dot = last.start, root = a == b }
    end
  end
  return nil
end

--- Infer structural context at a cursor. Unsupported syntax never falls back to root.
function M.complete(expression, cursor, tree, api)
  local all = Tokenizer.tokenize(expression)
  if not all then return nil end
  local start, finish, partial = cursor, cursor, ""
  local quoted, numeric = false, false
  for _, token in ipairs(all) do
    if token.kind == "comment" and token.start < cursor and cursor <= token.finish then return nil end
    if (token.kind == "string" and token.start < cursor and cursor < token.finish)
      or (token.kind == "unfinished_string" and token.start < cursor and cursor <= token.finish)
    then
      local ok, decoded = pcall(vim.json.decode, expression:sub(token.start + 1, cursor) .. '"')
      if not ok or type(decoded) ~= "string" then return nil end
      start, finish, partial, quoted = token.start, token.finish, decoded, true
      break
    end
    if token.kind == "identifier" and token.start <= cursor and cursor <= token.finish then
      start, finish = token.start, token.finish
      partial = expression:sub(start + 1, cursor)
      break
    end
    if token.kind == "number" and token.start <= cursor and cursor <= token.finish then
      start, finish, numeric = token.start, token.finish, true
      partial = expression:sub(start + 1, cursor)
      break
    end
  end
  local prefix = expression:sub(1, start)
  local tokens = significant(prefix)
  if not tokens then return nil end
  api.full_tokens = significant(expression)
  -- Keep the current partial identifier for object-key recognition only.
  local result = analyse(tokens, 1, #tokens, tree and { tree } or {}, api, 1)
  if not result then return nil end
  if quoted and result.kind ~= "key_argument" then return nil end
  if numeric and result.kind ~= "key_argument" and result.kind ~= "indices" then return nil end
  if result.kind == "value_start" and partial ~= "" then return nil end
  if result.kind == "key_argument" and not quoted and not numeric and start ~= cursor then return nil end
  result.quoted = quoted
  result.numeric = numeric
  if result.kind == "indices" then
    result.replace_start, result.replace_end = result.bracket, finish
    local close = expression:match("^%s*()%]", finish + 1)
    if close then result.replace_end = close end
  elseif result.kind == "object_key" or result.kind == "key_argument" or result.kind == "value_start" then
    result.replace_start, result.replace_end = start, finish
  else
    result.replace_start, result.replace_end = result.dot, finish
  end
  result.partial = partial
  return result
end

function M.function_range(expression, cursor)
  local tokens = Tokenizer.tokenize(expression)
  if not tokens then return nil end
  local start, finish = cursor, cursor
  for _, token in ipairs(tokens) do
    if (token.kind == "string" or token.kind == "unfinished_string" or token.kind == "comment")
      and token.start < cursor and cursor <= token.finish then return nil end
    if token.kind == "identifier" and token.start <= cursor and cursor <= token.finish then
      start, finish = token.start, token.finish
      break
    end
  end
  local before = significant(expression:sub(1, start))
  if before and #before > 0 and before[#before].text == "|" then
    return start, finish, expression:sub(start + 1, cursor)
  end
end

return M
