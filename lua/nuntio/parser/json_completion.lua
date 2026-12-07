local JsonCursor = require("nuntio.parser.json_cursor")

local M = {}

local cache = {}
local cache_order = {}
local CACHE_LIMIT = 8
local DEFAULT_LIMIT = 50
local DEFAULT_ARRAY_SAMPLES = 100
local jq_functions = {
  "select", "map", "map_values", "length", "keys", "values", "has",
  "contains", "sort", "sort_by", "group_by", "unique", "unique_by",
  "first", "last", "reverse", "type", "tonumber", "tostring",
}

local function bracket_end(path, start)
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
end

local function unescape_key(value)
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

--- Return a bounded, response-specific parsed tree.
---@param body string
---@param cache_key? string
---@return NuntioJsonNode|nil
function M.get_tree(body, cache_key)
  local key = cache_key or body
  if cache[key] then return cache[key] end
  local tree = JsonCursor.parse_tree(body)
  if not tree then return nil end
  cache[key] = tree
  cache_order[#cache_order + 1] = key
  while #cache_order > CACHE_LIMIT do
    local old = table.remove(cache_order, 1)
    cache[old] = nil
  end
  return tree
end

--- Remove an entry from the bounded response tree cache.
---@param cache_key? string
function M.invalidate(cache_key)
  if cache_key then
    cache[cache_key] = nil
    for i = #cache_order, 1, -1 do
      if cache_order[i] == cache_key then table.remove(cache_order, i) end
    end
  else
    cache, cache_order = {}, {}
  end
end

local function parse_path(path, dialect)
  local tokens = {}
  if dialect == "jsonpath" then
    if path == "" or path == "$" or path == "." then return tokens end
    local pos = 1
    if path:sub(1, 1) == "$" then
      pos = 2
    elseif path:sub(1, 1) ~= "." then
      return nil
    end
    while pos <= #path do
      local ch = path:sub(pos, pos)
      if ch == "." then
        pos = pos + 1
        local key = path:match("^([%w_%-]+)", pos)
        if not key then return nil end
        tokens[#tokens + 1] = { kind = "key", value = key }
        pos = pos + #key
      elseif ch == "[" then
        local close = bracket_end(path, pos)
        if not close then return nil end
        local inner = path:sub(pos + 1, close - 1)
        if inner == "*" then
          tokens[#tokens + 1] = { kind = "wildcard" }
        elseif inner:match("^%d+$") then
          tokens[#tokens + 1] = { kind = "index", value = tonumber(inner) }
        elseif (inner:sub(1, 1) == "'" and inner:sub(-1) == "'")
          or (inner:sub(1, 1) == '"' and inner:sub(-1) == '"')
        then
          local key = unescape_key(inner:sub(2, -2))
          tokens[#tokens + 1] = { kind = "key", value = key }
        else
          return nil
        end
        pos = close + 1
      else
        return nil
      end
    end
    return tokens
  end

  if path == "" or path == "." then return tokens end
  if path:sub(1, 1) ~= "." then return nil end
  local pos = 2
  while pos <= #path do
    local ch = path:sub(pos, pos)
    if ch == "." then
      pos = pos + 1
      local key = path:match("^([%w_%-]+)", pos)
      if not key then return nil end
      tokens[#tokens + 1] = { kind = "key", value = key }
      pos = pos + #key
    elseif ch == "[" then
      local next_ch = path:sub(pos + 1, pos + 1)
      if next_ch == "]" then
        tokens[#tokens + 1] = { kind = "wildcard" }
        pos = pos + 2
      else
        local close = bracket_end(path, pos)
        if not close then return nil end
        local inner = path:sub(pos + 1, close - 1)
        if inner:match("^%d+$") then
          tokens[#tokens + 1] = { kind = "index", value = tonumber(inner) }
        elseif inner:sub(1, 1) == '"' then
          local ok, key = pcall(vim.json.decode, inner)
          if not ok then return nil end
          tokens[#tokens + 1] = { kind = "key", value = key }
        else
          return nil
        end
        pos = close + 1
      end
    else
      local key = path:match("^([%w_%-]+)", pos)
      if not key then return nil end
      tokens[#tokens + 1] = { kind = "key", value = key }
      pos = pos + #key
    end
  end
  return tokens
end

local function child_by_key(node, key)
  for _, child in ipairs(node.children or {}) do
    if child.key == key then return child end
  end
end

local function resolve_nodes(tree, tokens, max_samples, initial_nodes)
  local nodes = initial_nodes or (tree and { tree } or {})
  local sample = { total = 0, sampled = 0, used = false }
  max_samples = math.max(1, max_samples or DEFAULT_ARRAY_SAMPLES)
  for _, token in ipairs(tokens or {}) do
    local next_nodes = {}
    for _, node in ipairs(nodes) do
      if token.kind == "key" and node.kind == "object" then
        local child = child_by_key(node, token.value)
        if child then next_nodes[#next_nodes + 1] = child end
      elseif token.kind == "index" and node.kind == "array" then
        local child = node.children[token.value + 1]
        if child and child.index == token.value then next_nodes[#next_nodes + 1] = child end
      elseif token.kind == "wildcard" then
        local children = node.children or {}
        sample.used = true
        sample.total = sample.total + #children
        local remaining = max_samples - sample.sampled
        local count = math.min(#children, math.max(0, remaining))
        for idx = 1, count do
          local child = children[idx]
          next_nodes[#next_nodes + 1] = child
          sample.sampled = sample.sampled + 1
        end
      end
    end
    nodes = next_nodes
    if #nodes == 0 then break end
  end
  return nodes, sample
end

local function make_candidate(label, insert_text, node, coverage, opts)
  local detail = node and node.kind or "property"
  local preview = ""
  if node then
    local lower = label:lower()
    local sensitive = opts.mask_sensitive_values ~= false and (
      lower:find("token", 1, true)
      or lower:find("password", 1, true)
      or lower:find("authorization", 1, true)
      or lower:find("secret", 1, true)
      or lower:find("api_key", 1, true)
      or lower:find("api-key", 1, true)
    )
    if sensitive then
      preview = "[masked]"
    elseif opts.show_value_previews ~= false then
      preview = JsonCursor.preview_value(node, opts.preview_max_length or 48)
    end
    if coverage then detail = detail .. " · " .. coverage end
  end
  return {
    label = label,
    insert_text = insert_text,
    kind = node and node.kind or "function",
    detail = detail,
    preview = preview,
    documentation = node and node.path or nil,
  }
end

local function key_insert(key, dialect)
  if key:match("^[%a_][%w_]*$") then
    return dialect == "jq" and ("." .. key) or ("." .. key)
  end
  if dialect == "jq" then
    return "[" .. vim.json.encode(key) .. "]"
  end
  return "['" .. key:gsub("\\", "\\\\"):gsub("'", "\\'") .. "']"
end

local function key_candidates(nodes, partial, dialect, opts, sample)
  local selected, selected_count = {}, 0
  local key_limit = math.max(1, opts.max_items or DEFAULT_LIMIT)
  for _, node in ipairs(nodes) do
    if node.kind == "object" then
      for _, child in ipairs(node.children or {}) do
        local key = child.key
        if key and key:sub(1, #partial) == partial and not selected[key] then
          if selected_count < key_limit then
            selected[key] = true
            selected_count = selected_count + 1
          else
            local largest
            for existing in pairs(selected) do
              if not largest or existing > largest then largest = existing end
            end
            if largest and key < largest then
              selected[largest] = nil
              selected[key] = true
            end
          end
        end
      end
    end
  end
  local keys = vim.tbl_keys(selected)
  table.sort(keys)
  local counts, first_node, types = {}, {}, {}
  for _, node in ipairs(nodes) do
    if node.kind == "object" then
      local seen_for_node = {}
      for _, child in ipairs(node.children or {}) do
        local key = child.key
        if key and selected[key] and not seen_for_node[key] then
          seen_for_node[key] = true
          counts[key] = (counts[key] or 0) + 1
          first_node[key] = first_node[key] or child
          types[key] = types[key] or {}
          types[key][child.kind] = true
        end
      end
    end
  end
  local candidates = {}
  for _, key in ipairs(keys) do
    local coverage
    if sample and sample.used then
      if sample.total > sample.sampled then
        coverage = string.format("%d/%d sampled of %d", counts[key], sample.sampled, sample.total)
      else
        coverage = string.format("%d/%d sampled", counts[key], sample.sampled)
      end
    elseif #nodes > 1 then
      coverage = string.format("%d/%d sampled", counts[key], #nodes)
    end
    local candidate = make_candidate(
      key,
      key_insert(key, dialect),
      first_node[key],
      coverage,
      opts
    )
    if vim.tbl_count(types[key]) > 1 then
      candidate.kind = "mixed"
      candidate.detail = "mixed type" .. (coverage and (" · " .. coverage) or "")
    end
    candidates[#candidates + 1] = candidate
  end
  return candidates
end

local function is_word_byte(ch)
  local byte = ch:byte()
  return byte ~= nil and (byte >= 128 or ch:match("[%w_%-]") ~= nil)
end

local function word_range(expression, cursor_col)
  local start = cursor_col + 1
  local finish = cursor_col
  while start > 1 and is_word_byte(expression:sub(start - 1, start - 1)) do start = start - 1 end
  while finish < #expression and is_word_byte(expression:sub(finish + 1, finish + 1)) do finish = finish + 1 end
  return start - 1, finish, expression:sub(start, finish)
end

local function jsonpath_context(expression, cursor_col)
  local start0, end0, partial = word_range(expression, cursor_col)
  local before = expression:sub(1, start0)
  local separator_pos = before:match("^.*()%.%s*$")
  if separator_pos then
    local parent_path = expression:sub(1, separator_pos - 1)
    local insert_start = separator_pos - 1
    if parent_path == "" then parent_path = "$" end
    return "properties", parent_path, partial, insert_start, end0
  end

  local bracket_start = expression:sub(1, cursor_col):match("^.*()%[%d*$")
  if bracket_start then
    local parent_path = expression:sub(1, bracket_start - 1)
    if parent_path == "" then parent_path = "$" end
    local close = expression:find("]", cursor_col + 1, true)
    local digits = expression:sub(bracket_start + 1, cursor_col):match("^(%d*)$") or ""
    return "indices", parent_path, digits, bracket_start - 1, close or end0
  end

  local before_cursor = expression:sub(1, cursor_col)
  if before_cursor == "$" or before_cursor == "." then
    return "properties", before_cursor == "." and "." or "$", "", cursor_col, end0
  end
  return nil
end

local function jq_context(expression, cursor_col)
  local before = expression:sub(1, cursor_col)
  local partial_start, partial_end, partial = word_range(expression, cursor_col)
  local lhs, rhs = before:match("^(.*)|%s*(.*)$")
  local rhs_start
  if lhs then
    rhs_start = before:find("|", 1, true) + 1
    while before:sub(rhs_start, rhs_start):match("%s") do rhs_start = rhs_start + 1 end
    local select_prefix, select_rhs = (rhs or ""):match("^(select%(%s*)(.*)$")
    if select_prefix then
      rhs = select_rhs
      rhs_start = rhs_start + #select_prefix
    end
  else
    local select_start, select_rhs = before:match("^(.*select%(%s*)(.*)$")
    if select_start then
      lhs = select_start:match("^(.*)|%s*") or "."
      rhs = select_rhs
      rhs_start = #select_start + 1
    else
      rhs = before
      rhs_start = 1
    end
  end
  if not lhs and before:match("|%s*$") then
    return "functions", nil, partial, partial_start, partial_end
  end
  rhs = vim.trim(rhs or "")
  local dot_pos = rhs:match("^.*()%.")
  if not dot_pos then return nil end
  local base = rhs:sub(1, dot_pos - 1)
  if base == "" then base = "." end
  local replace_start = rhs_start + dot_pos - 2
  return "properties", base, partial, replace_start, partial_end, lhs and vim.trim(lhs) or nil
end

local function split_pipeline(expression)
  local stages, start = {}, 1
  local quote, escaped = nil, false
  for pos = 1, #expression do
    local ch = expression:sub(pos, pos)
    if escaped then
      escaped = false
    elseif ch == "\\" and quote then
      escaped = true
    elseif quote then
      if ch == quote then quote = nil end
    elseif ch == "'" or ch == '"' then
      quote = ch
    elseif ch == "|" then
      stages[#stages + 1] = vim.trim(expression:sub(start, pos - 1))
      start = pos + 1
    end
  end
  stages[#stages + 1] = vim.trim(expression:sub(start))
  return stages
end

local function resolve_jq_pipeline(tree, expression, max_samples)
  local nodes = tree and { tree } or {}
  local sample = { total = 0, sampled = 0, used = false }
  for _, stage in ipairs(split_pipeline(expression)) do
    local tokens = parse_path(stage, "jq")
    if not tokens then return nil, nil end
    local next_nodes, stage_sample = resolve_nodes(nil, tokens, max_samples, nodes)
    nodes = next_nodes
    if stage_sample.used then
      sample.used = true
      sample.total = sample.total + stage_sample.total
      sample.sampled = sample.sampled + stage_sample.sampled
    end
    if #nodes == 0 then break end
  end
  return nodes, sample
end

local function bounded_unique(candidates, max_items, wildcard)
  local unique, seen = {}, {}
  for _, candidate in ipairs(candidates) do
    local key = candidate.label .. "\0" .. candidate.insert_text
    if not seen[key] then
      seen[key] = true
      unique[#unique + 1] = candidate
    end
  end
  if #unique <= max_items then return unique end
  local limited, wildcard_item = {}, nil
  for _, candidate in ipairs(unique) do
    if wildcard and candidate.label == wildcard then
      wildcard_item = candidate
      break
    end
  end
  local other_limit = max_items - (wildcard_item and 1 or 0)
  for _, candidate in ipairs(unique) do
    if not (wildcard and candidate.label == wildcard) and #limited < other_limit then
      limited[#limited + 1] = candidate
    end
  end
  if wildcard_item then
    limited[#limited + 1] = wildcard_item
  end
  return limited
end

--- Compute structural candidates. Cursor columns and replacement ranges are 0-based
--- UTF-8 byte offsets; replacement ends are exclusive.
---@param opts { tree: NuntioJsonNode, expression: string, cursor_col: integer, dialect?: "jsonpath"|"jq", max_items?: integer, max_array_samples?: integer }
---@return { candidates: table[], replace_start: integer, replace_end: integer, status: string }
function M.complete(opts)
  opts = opts or {}
  local expression = opts.expression or ""
  local cursor_col = math.max(0, math.min(opts.cursor_col or #expression, #expression))
  local dialect = opts.dialect or "jsonpath"
  local settings = vim.tbl_extend("force", {
    max_items = DEFAULT_LIMIT,
    max_array_samples = DEFAULT_ARRAY_SAMPLES,
    show_value_previews = true,
    mask_sensitive_values = true,
    preview_max_length = 48,
  }, opts)

  if dialect == "jq" then
    local before = expression:sub(1, cursor_col)
    local pipeline_text = before:match("^.*|%s*(.*)$")
    if pipeline_text and pipeline_text:match("^[%w_]*$") then
      local candidates = {}
      local s, e = word_range(expression, cursor_col)
      local partial = expression:sub(s + 1, e)
      for _, name in ipairs(jq_functions) do
        if name:sub(1, #partial) == partial then
          local suffix = (name == "map" or name == "select") and "(.)" or ""
          candidates[#candidates + 1] = make_candidate(name, name .. suffix, nil, nil, settings)
        end
      end
      local limited = {}
      for i = 1, math.min(#candidates, settings.max_items) do limited[i] = candidates[i] end
      return {
        candidates = limited,
        replace_start = s,
        replace_end = e,
        status = "functions",
      }
    end
  end

  local context = dialect == "jq" and { jq_context(expression, cursor_col) } or { jsonpath_context(expression, cursor_col) }
  local kind, parent_path, partial, replace_start, replace_end, pipe_parent = unpack(context)
  if not kind then return { candidates = {}, replace_start = cursor_col, replace_end = cursor_col, status = "unsupported" } end

  local base_dialect = dialect
  local parent_nodes
  local sample
  if dialect == "jq" and pipe_parent then
    local pipe_nodes, pipe_sample = resolve_jq_pipeline(opts.tree, pipe_parent, settings.max_array_samples)
    if not pipe_nodes then
      return { candidates = {}, replace_start = replace_start or cursor_col, replace_end = replace_end or cursor_col, status = "unsupported" }
    end
    local rhs_tokens = parse_path(parent_path, "jq")
    if not rhs_tokens then
      return { candidates = {}, replace_start = replace_start or cursor_col, replace_end = replace_end or cursor_col, status = "unsupported" }
    end
    parent_nodes, sample = resolve_nodes(nil, rhs_tokens, settings.max_array_samples, pipe_nodes)
    if pipe_sample.used then
      sample.used = true
      sample.total = sample.total + pipe_sample.total
      sample.sampled = sample.sampled + pipe_sample.sampled
    end
  else
    local tokens = parse_path(parent_path, base_dialect)
    if not tokens then
      return { candidates = {}, replace_start = replace_start or cursor_col, replace_end = replace_end or cursor_col, status = "unsupported" }
    end
    parent_nodes, sample = resolve_nodes(opts.tree, tokens, settings.max_array_samples)
  end

  local candidates = {}
  if kind == "indices" then
    for _, node in ipairs(parent_nodes) do
      if node.kind == "array" then
        local count = math.min(#(node.children or {}), settings.max_array_samples)
        for idx = 0, count - 1 do
          if partial == "" or tostring(idx):sub(1, #partial) == partial then
          local child = node.children[idx + 1]
          candidates[#candidates + 1] = make_candidate(
            "[" .. idx .. "]",
            "[" .. idx .. "]",
            child,
            nil,
            settings
          )
          end
        end
        local wildcard = dialect == "jq" and "[]" or "[*]"
        candidates[#candidates + 1] = make_candidate(wildcard, wildcard, nil, "All elements", settings)
      end
    end
  elseif kind == "properties" then
    candidates = key_candidates(parent_nodes, partial or "", dialect, settings, sample)
  end

  local wildcard = kind == "indices" and (dialect == "jq" and "[]" or "[*]") or nil
  local unique = bounded_unique(candidates, settings.max_items, wildcard)
  return {
    candidates = unique,
    replace_start = replace_start or cursor_col,
    replace_end = replace_end or cursor_col,
    status = kind,
  }
end

return M
