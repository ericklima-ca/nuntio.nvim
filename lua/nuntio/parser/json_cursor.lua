local M = {}

---@class NuntioJsonNode
---@field kind "object"|"array"|"string"|"number"|"boolean"|"null"
---@field path string Exact JSONPath (e.g. "$.items[0].price")
---@field jq_path string JQ-compatible path (e.g. ".items[0].price")
---@field sibling_path? string Wildcard JSONPath across enclosing array (e.g. "$.items[*].price")
---@field sibling_jq? string JQ projection across enclosing array (e.g. ".items[].price")
---@field key? string Object key name if this node is a property value
---@field index? integer 0-based array index if this node is an array element
---@field raw string Exact raw JSON slice from source text
---@field value any Decoded primitive value (nil for objects/arrays; vim.NIL for null)
---@field start_line integer 0-based value start line
---@field start_col integer 0-based value start column (bytes)
---@field end_line integer 0-based value end line
---@field end_col integer 0-based value end column (exclusive)
---@field entry_start_line integer 0-based entry start line (includes object key)
---@field entry_start_col integer 0-based entry start col (includes object key)
---@field children NuntioJsonNode[]
---@field parent? NuntioJsonNode

--- Append an object key segment to a JSONPath string
---@param base string
---@param key string
---@return string
function M.join_key(base, key)
  if key:match("^[%a_][%w_]*$") then
    return base .. "." .. key
  end
  local escaped = key:gsub("\\", "\\\\"):gsub("'", "\\'")
  return base .. "['" .. escaped .. "']"
end

--- Append an object key segment to a JQ path string
---@param base string
---@param key string
---@return string
function M.join_jq_key(base, key)
  local prefix = (base == ".") and "" or base
  if key:match("^[%a_][%w_]*$") then
    return prefix .. "." .. key
  end
  local escaped = key:gsub("\\", "\\\\"):gsub('"', '\\"')
  return (base == "." and "." or base) .. '["' .. escaped .. '"]'
end

--- Build wildcard sibling paths (JSONPath + JQ) if any ancestor is an array element
---@param segments { kind: "key"|"index", value: string|integer }[]
---@return string|nil sibling_path, string|nil sibling_jq
local function build_sibling_paths(segments)
  local has_index = false
  for _, seg in ipairs(segments) do
    if seg.kind == "index" then
      has_index = true
      break
    end
  end
  if not has_index then
    return nil, nil
  end

  local jp = "$"
  local jq = "."
  for _, seg in ipairs(segments) do
    if seg.kind == "index" then
      jp = jp .. "[*]"
      jq = (jq == "." and ".[]" or (jq .. "[]"))
    else
      jp = M.join_key(jp, seg.value)
      jq = M.join_jq_key(jq, seg.value)
    end
  end
  return jp, jq
end

--- Parse a JSON string into an annotated lossless AST with exact 0-based line/col spans.
--- Returns nil on invalid or empty JSON without throwing.
---@param str string
---@return NuntioJsonNode|nil tree
function M.parse_tree(str)
  if type(str) ~= "string" or str == "" then
    return nil
  end

  local n = #str
  local pos = 1
  local line = 0
  local col = 0

  local function advance_to(target)
    while pos < target do
      local nl = str:find("\n", pos, true)
      if nl and nl < target then
        line = line + 1
        col = 0
        pos = nl + 1
      else
        col = col + (target - pos)
        pos = target
      end
    end
  end

  local function skip_ws()
    while pos <= n do
      local b = str:byte(pos)
      if b == 32 or b == 9 or b == 13 then
        pos = pos + 1
        col = col + 1
      elseif b == 10 then
        pos = pos + 1
        line = line + 1
        col = 0
      else
        break
      end
    end
  end

  local function scan_string()
    if pos > n or str:byte(pos) ~= 34 then
      return nil
    end
    local s_pos = pos
    local s_line, s_col = line, col
    local j = pos + 1
    while j <= n do
      local found = str:find('["\\]', j)
      if not found then
        return nil
      end
      if str:byte(found) == 92 then
        j = found + 2
      else
        advance_to(found + 1)
        local raw = str:sub(s_pos, found)
        local ok, val = pcall(vim.json.decode, raw)
        if not ok then
          val = raw:sub(2, -2)
        end
        return raw, val, s_line, s_col, line, col
      end
    end
    return nil
  end

  local parse_value

  parse_value = function(path, jq_path, segments, parent, key, index, entry_line, entry_col)
    skip_ws()
    if pos > n then
      return nil
    end

    local v_pos = pos
    local v_line, v_col = line, col
    local e_line = entry_line or v_line
    local e_col = entry_col or v_col
    local sib_jp, sib_jq = build_sibling_paths(segments)
    local b = str:byte(pos)

    if b == 123 then -- '{'
      pos = pos + 1
      col = col + 1
      local node = {
        kind = "object",
        path = path,
        jq_path = jq_path,
        sibling_path = sib_jp,
        sibling_jq = sib_jq,
        key = key,
        index = index,
        raw = "",
        value = nil,
        start_line = v_line,
        start_col = v_col,
        end_line = v_line,
        end_col = v_col + 1,
        entry_start_line = e_line,
        entry_start_col = e_col,
        children = {},
        parent = parent,
      }

      skip_ws()
      if pos <= n and str:byte(pos) == 125 then
        pos = pos + 1
        col = col + 1
        node.raw = str:sub(v_pos, pos - 1)
        node.end_line = line
        node.end_col = col
        return node
      end

      while pos <= n do
        skip_ws()
        local k_raw, k_val, k_line, k_col = scan_string()
        if not k_raw then
          return nil
        end
        skip_ws()
        if pos > n or str:byte(pos) ~= 58 then -- ':'
          return nil
        end
        pos = pos + 1
        col = col + 1

        local child_path = M.join_key(path, k_val)
        local child_jq = M.join_jq_key(jq_path, k_val)
        local child_segs = {}
        for i, s in ipairs(segments) do child_segs[i] = s end
        table.insert(child_segs, { kind = "key", value = k_val })

        local child = parse_value(child_path, child_jq, child_segs, node, k_val, nil, k_line, k_col)
        if not child then
          return nil
        end
        table.insert(node.children, child)

        skip_ws()
        if pos > n then
          return nil
        end
        local sep = str:byte(pos)
        if sep == 44 then -- ','
          pos = pos + 1
          col = col + 1
        elseif sep == 125 then -- '}'
          pos = pos + 1
          col = col + 1
          node.raw = str:sub(v_pos, pos - 1)
          node.end_line = line
          node.end_col = col
          return node
        else
          return nil
        end
      end
      return nil
    elseif b == 91 then -- '['
      pos = pos + 1
      col = col + 1
      local node = {
        kind = "array",
        path = path,
        jq_path = jq_path,
        sibling_path = sib_jp,
        sibling_jq = sib_jq,
        key = key,
        index = index,
        raw = "",
        value = nil,
        start_line = v_line,
        start_col = v_col,
        end_line = v_line,
        end_col = v_col + 1,
        entry_start_line = e_line,
        entry_start_col = e_col,
        children = {},
        parent = parent,
      }

      skip_ws()
      if pos <= n and str:byte(pos) == 93 then
        pos = pos + 1
        col = col + 1
        node.raw = str:sub(v_pos, pos - 1)
        node.end_line = line
        node.end_col = col
        return node
      end

      local idx = 0
      while pos <= n do
        local child_path = path .. "[" .. tostring(idx) .. "]"
        local child_jq = (jq_path == "." and (".[" .. tostring(idx) .. "]") or (jq_path .. "[" .. tostring(idx) .. "]"))
        local child_segs = {}
        for i, s in ipairs(segments) do child_segs[i] = s end
        table.insert(child_segs, { kind = "index", value = idx })

        local child = parse_value(child_path, child_jq, child_segs, node, nil, idx, nil, nil)
        if not child then
          return nil
        end
        table.insert(node.children, child)
        idx = idx + 1

        skip_ws()
        if pos > n then
          return nil
        end
        local sep = str:byte(pos)
        if sep == 44 then -- ','
          pos = pos + 1
          col = col + 1
        elseif sep == 93 then -- ']'
          pos = pos + 1
          col = col + 1
          node.raw = str:sub(v_pos, pos - 1)
          node.end_line = line
          node.end_col = col
          return node
        else
          return nil
        end
      end
      return nil
    elseif b == 34 then -- string
      local s_raw, s_val, sl, sc, el, ec = scan_string()
      if not s_raw then
        return nil
      end
      return {
        kind = "string",
        path = path,
        jq_path = jq_path,
        sibling_path = sib_jp,
        sibling_jq = sib_jq,
        key = key,
        index = index,
        raw = s_raw,
        value = s_val,
        start_line = sl,
        start_col = sc,
        end_line = el,
        end_col = ec,
        entry_start_line = e_line,
        entry_start_col = e_col,
        children = {},
        parent = parent,
      }
    else
      -- number, boolean, or null
      local j = pos
      while j <= n do
        local c = str:byte(j)
        if c == 32 or c == 9 or c == 10 or c == 13 or c == 44 or c == 125 or c == 93 then
          break
        end
        j = j + 1
      end
      local raw = str:sub(pos, j - 1)
      if raw == "" then
        return nil
      end
      advance_to(j)

      local kind, val
      if raw == "true" then
        kind, val = "boolean", true
      elseif raw == "false" then
        kind, val = "boolean", false
      elseif raw == "null" then
        kind, val = "null", vim.NIL
      else
        local num = tonumber(raw)
        if num == nil then
          return nil
        end
        kind, val = "number", num
      end

      return {
        kind = kind,
        path = path,
        jq_path = jq_path,
        sibling_path = sib_jp,
        sibling_jq = sib_jq,
        key = key,
        index = index,
        raw = raw,
        value = val,
        start_line = v_line,
        start_col = v_col,
        end_line = line,
        end_col = col,
        entry_start_line = e_line,
        entry_start_col = e_col,
        children = {},
        parent = parent,
      }
    end
  end

  local root = parse_value("$", ".", {}, nil, nil, nil, nil, nil)
  if not root then
    return nil
  end
  skip_ws()
  if pos <= n then
    return nil
  end
  return root
end

--- Check whether (row, col) falls inside a node's entry span.
---@param node NuntioJsonNode
---@param row integer 0-based
---@param col integer 0-based
---@return boolean
local function contains_pos(node, row, col)
  if row < node.entry_start_line or row > node.end_line then
    return false
  end
  if row == node.entry_start_line and col < node.entry_start_col then
    return false
  end
  if row == node.end_line and col >= node.end_col then
    return false
  end
  return true
end

--- Find the deepest JSON node at 0-based `(row, col)`.
--- If cursor lands on indentation or trailing comma of a property/element line,
--- resolves directly to that line's entry for ergonomic keyboard navigation.
---@param tree_or_str NuntioJsonNode|string
---@param row integer 0-based line within the JSON text
---@param col integer 0-based byte column
---@return NuntioJsonNode|nil
function M.node_at_pos(tree_or_str, row, col)
  local tree = type(tree_or_str) == "string" and M.parse_tree(tree_or_str) or tree_or_str
  if not tree then
    return nil
  end

  local best = nil
  local function walk_exact(node)
    if not contains_pos(node, row, col) then
      return
    end
    best = node
    for _, child in ipairs(node.children) do
      if row >= child.entry_start_line and row <= child.end_line then
        walk_exact(child)
      end
    end
  end
  walk_exact(tree)

  -- Ergonomic line fallback: if cursor sits on indentation/comma on a line where a deeper child starts,
  -- pick that child (e.g. col 0 on `  "price": 129.90,` resolves to `$.items[0].price`).
  local line_match = nil
  local function walk_line(node)
    if row < node.entry_start_line or row > node.end_line then
      return
    end
    if node.entry_start_line == row and node ~= tree then
      -- Prefer the earliest/deepest entry starting on `row`
      if not line_match or node.entry_start_col > line_match.entry_start_col then
        line_match = node
      end
    end
    for _, child in ipairs(node.children) do
      if row >= child.entry_start_line and row <= child.end_line then
        walk_line(child)
      end
    end
  end

  if not best or (best.kind == "object" or best.kind == "array") then
    walk_line(tree)
    if line_match and (not best or (line_match.entry_start_line == row and best.entry_start_line < row)) then
      return line_match
    end
  end

  return best
end

--- Suggest a clean snake_case variable name for `# @env-json-key` from a JSON node.
---@param node NuntioJsonNode
---@return string
function M.suggest_var_name(node)
  local name = node and node.key
  if not name and node and node.parent and node.parent.key then
    name = node.parent.key .. "_item"
  end
  name = name or "value"
  -- Convert camelCase to snake_case
  name = name:gsub("(%l)(%u)", "%1_%2"):lower()
  name = name:gsub("[^%w_]+", "_"):gsub("^_+", ""):gsub("_+$", "")
  if name == "" or name:match("^%d") then
    name = "var_" .. name
  end
  return name
end

--- Produce a clean value string for clipboard copy (unquoted string, raw number/bool/null, or formatted JSON).
---@param node NuntioJsonNode
---@return string
function M.value_for_copy(node)
  if not node then return "" end
  if node.kind == "string" then
    return tostring(node.value or "")
  elseif node.kind == "number" or node.kind == "boolean" or node.kind == "null" then
    return node.raw
  end
  local Utils = require("nuntio.utils")
  return Utils.format_json(node.raw)
end

--- Build a concise 1-line preview string for display in popups or trees.
---@param node NuntioJsonNode
---@param max_len? integer
---@return string
function M.preview_value(node, max_len)
  max_len = max_len or 48
  if not node then return "" end
  local text
  if node.kind == "object" then
    text = string.format("{%d %s}", #node.children, #node.children == 1 and "key" or "keys")
  elseif node.kind == "array" then
    text = string.format("[%d %s]", #node.children, #node.children == 1 and "item" or "items")
  else
    text = node.raw
  end
  if #text > max_len then
    return text:sub(1, math.max(4, max_len - 1)) .. "…"
  end
  return text
end

--- Build tailored `# @assert` candidate directives for a single JSON node.
---@param node NuntioJsonNode
---@return { label: string, directive: string }[]
function M.assertion_options(node)
  if not node then return {} end
  local path = node.path
  -- Bracketed paths with spaces cannot be split by Assertions.parse whitespace tokenizer unless quoted;
  -- standard dot/bracket paths without spaces work directly.
  if path:find("%s") then
    return {}
  end

  local opts = {}
  table.insert(opts, {
    label = string.format("Exists:      # @assert body %s exists", path),
    directive = string.format("# @assert body %s exists", path),
  })

  if node.kind == "string" then
    local val = tostring(node.value or "")
    if #val <= 80 and not val:find("\n", 1, true) then
      local quoted = nil
      if not val:find('"', 1, true) then
        quoted = '"' .. val .. '"'
      elseif not val:find("'", 1, true) then
        quoted = "'" .. val .. "'"
      end
      if quoted then
        table.insert(opts, {
          label = string.format("Equals:      # @assert body %s == %s", path, quoted),
          directive = string.format("# @assert body %s == %s", path, quoted),
        })
        if #val >= 3 then
          local sub = val:sub(1, math.min(24, #val))
          local qsub = not sub:find('"', 1, true) and ('"' .. sub .. '"') or ("'" .. sub .. "'")
          table.insert(opts, {
            label = string.format("Contains:    # @assert body %s contains %s", path, qsub),
            directive = string.format("# @assert body %s contains %s", path, qsub),
          })
        end
      end
    end
  elseif node.kind == "number" then
    table.insert(opts, {
      label = string.format("Equals:      # @assert body %s == %s", path, node.raw),
      directive = string.format("# @assert body %s == %s", path, node.raw),
    })
    if type(node.value) == "number" and node.value > 0 then
      table.insert(opts, {
        label = string.format("Positive:    # @assert body %s > 0", path),
        directive = string.format("# @assert body %s > 0", path),
      })
    end
  elseif node.kind == "boolean" then
    table.insert(opts, {
      label = string.format("Equals:      # @assert body %s == %s", path, node.raw),
      directive = string.format("# @assert body %s == %s", path, node.raw),
    })
  elseif node.kind == "null" then
    table.insert(opts, {
      label = string.format("Is null:     # @assert body %s == null", path),
      directive = string.format("# @assert body %s == null", path),
    })
  elseif node.kind == "array" and #node.children > 0 then
    table.insert(opts, {
      label = string.format("Non-empty:   # @assert body %s[0] exists", path),
      directive = string.format("# @assert body %s[0] exists", path),
    })
  end

  return opts
end

return M
