local Utils = require("nuntio.utils")

local M = {}

---@type string|nil
local cached_backend = nil

--- Detect the best available YAML-to-JSON backend without requiring any mandatory dependency.
---@return "yq"|"python3"|"ruby"|"lua"
function M.available_backend()
  if cached_backend then
    return cached_backend
  end

  if vim.fn.executable("yq") == 1 then
    -- Verify yq supports JSON output (mikefarah/yq or kislyuk/yq)
    local out = vim.fn.system({ "yq", "-o=json", "." }, "a: 1\n")
    if vim.v.shell_error == 0 and out and out:find('"a"') then
      cached_backend = "yq"
      return cached_backend
    end
  end

  if vim.fn.executable("python3") == 1 then
    vim.fn.system({ "python3", "-c", "import yaml, json" })
    if vim.v.shell_error == 0 then
      cached_backend = "python3"
      return cached_backend
    end
  end

  if vim.fn.executable("ruby") == 1 then
    vim.fn.system({ "ruby", "-ryaml", "-rjson", "-e", "exit 0" })
    if vim.v.shell_error == 0 then
      cached_backend = "ruby"
      return cached_backend
    end
  end

  cached_backend = "lua"
  return cached_backend
end

--- Strip trailing YAML comment `# ...` outside of single or double quotes.
---@param s string
---@return string
local function strip_comment(s)
  local in_single = false
  local in_double = false
  local i = 1
  local n = #s
  while i <= n do
    local ch = s:sub(i, i)
    if ch == "\\" and in_double then
      i = i + 2
    elseif ch == "'" and not in_double then
      in_single = not in_single
      i = i + 1
    elseif ch == '"' and not in_single then
      in_double = not in_double
      i = i + 1
    elseif ch == "#" and not in_single and not in_double then
      if i == 1 or s:sub(i - 1, i - 1):match("%s") then
        return Utils.trim(s:sub(1, i - 1))
      end
      i = i + 1
    else
      i = i + 1
    end
  end
  return Utils.trim(s)
end

--- Find the first unquoted `:` followed by whitespace or end-of-line in a YAML line.
---@param s string
---@return integer|nil
local function find_mapping_colon(s)
  local in_single = false
  local in_double = false
  local depth = 0
  local i = 1
  local n = #s
  while i <= n do
    local ch = s:sub(i, i)
    if ch == "\\" and in_double then
      i = i + 2
    elseif ch == "'" and not in_double then
      in_single = not in_single
      i = i + 1
    elseif ch == '"' and not in_single then
      in_double = not in_double
      i = i + 1
    elseif not in_single and not in_double then
      if ch == "{" or ch == "[" then
        depth = depth + 1
      elseif ch == "}" or ch == "]" then
        depth = math.max(0, depth - 1)
      elseif ch == ":" and depth == 0 then
        local nxt = s:sub(i + 1, i + 1)
        if nxt == "" or nxt:match("%s") then
          return i
        end
      end
      i = i + 1
    else
      i = i + 1
    end
  end
  return nil
end

--- Split a YAML flow sequence/mapping string on top-level commas.
---@param s string
---@return string[]
local function split_flow_commas(s)
  local parts = {}
  local cur_start = 1
  local in_single = false
  local in_double = false
  local depth = 0
  local i = 1
  local n = #s
  while i <= n do
    local ch = s:sub(i, i)
    if ch == "\\" and in_double then
      i = i + 2
    elseif ch == "'" and not in_double then
      in_single = not in_single
      i = i + 1
    elseif ch == '"' and not in_single then
      in_double = not in_double
      i = i + 1
    elseif not in_single and not in_double then
      if ch == "{" or ch == "[" then
        depth = depth + 1
      elseif ch == "}" or ch == "]" then
        depth = math.max(0, depth - 1)
      elseif ch == "," and depth == 0 then
        table.insert(parts, Utils.trim(s:sub(cur_start, i - 1)))
        cur_start = i + 1
      end
      i = i + 1
    else
      i = i + 1
    end
  end
  local tail = Utils.trim(s:sub(cur_start))
  if tail ~= "" then
    table.insert(parts, tail)
  end
  return parts
end

--- Parse a YAML scalar or inline flow collection (`{...}` / `[...]`).
---@param raw string
---@return any
local function parse_scalar(raw)
  local s = Utils.trim(raw or "")
  if s == "" or s == "null" or s == "~" or s == "Null" or s == "NULL" then
    return nil
  end
  if s == "true" or s == "True" or s == "TRUE" then return true end
  if s == "false" or s == "False" or s == "FALSE" then return false end

  -- Quoted strings
  if #s >= 2 and s:sub(1, 1) == '"' and s:sub(-1) == '"' then
    local ok, decoded = pcall(vim.json.decode, s)
    if ok then return decoded end
    return s:sub(2, -2)
  end
  if #s >= 2 and s:sub(1, 1) == "'" and s:sub(-1) == "'" then
    return (s:sub(2, -2):gsub("''", "'"))
  end

  -- Inline flow array `[a, b]`
  if s:sub(1, 1) == "[" and s:sub(-1) == "]" then
    local inner = Utils.trim(s:sub(2, -2))
    if inner == "" then return {} end
    local arr = {}
    for _, part in ipairs(split_flow_commas(inner)) do
      table.insert(arr, parse_scalar(part))
    end
    return arr
  end

  -- Inline flow object `{k: v}`
  if s:sub(1, 1) == "{" and s:sub(-1) == "}" then
    local inner = Utils.trim(s:sub(2, -2))
    if inner == "" then return {} end
    local obj = {}
    for _, part in ipairs(split_flow_commas(inner)) do
      local c = find_mapping_colon(part)
      if c then
        local k = parse_scalar(part:sub(1, c - 1))
        local v = parse_scalar(part:sub(c + 1))
        if k ~= nil then
          obj[tostring(k)] = v
        end
      end
    end
    return obj
  end

  -- Numeric literal (preserve string versions like "3.0.3" as strings!)
  if s:match("^%-?%d+$") or s:match("^%-?%d+%.%d+$") or s:match("^%-?%d+%.?%d*[eE][%+%-]?%d+$") then
    local num = tonumber(s)
    if num ~= nil then return num end
  end

  return s
end

--- Pure-Lua OpenAPI YAML subset parser (fallback when yq/python3-yaml/ruby are unavailable).
--- Handles standard indentation-based mappings, sequences, inline flow collections, and block scalars.
---@param text string
---@return table|nil, string|nil
function M.parse_lua_yaml(text)
  local raw_lines = Utils.split_lines(text)
  local entries = {}

  for idx, raw in ipairs(raw_lines) do
    local indent = #(raw:match("^( *)") or "")
    local cleaned = strip_comment(raw)
    if cleaned ~= "" and cleaned ~= "---" and cleaned ~= "..." then
      table.insert(entries, {
        indent = indent,
        text = cleaned,
        raw = raw,
        orig_idx = idx,
      })
    end
  end

  if #entries == 0 then
    return nil, "empty YAML document"
  end

  local pos = 1
  local count = #entries

  local parse_block

  local function collect_block_scalar(parent_indent, folded)
    local start_orig = entries[pos - 1].orig_idx + 1
    local block_lines = {}
    local block_indent = nil
    local i = start_orig
    while i <= #raw_lines do
      local rl = raw_lines[i]
      local trimmed = Utils.trim(rl)
      if trimmed == "" then
        table.insert(block_lines, "")
        i = i + 1
      else
        local ind = #(rl:match("^( *)") or "")
        if ind <= parent_indent then
          break
        end
        block_indent = block_indent or ind
        table.insert(block_lines, rl:sub(block_indent + 1))
        i = i + 1
      end
    end
    -- Advance entries cursor past consumed raw lines
    while pos <= count and entries[pos].orig_idx < i do
      pos = pos + 1
    end
    while #block_lines > 0 and block_lines[#block_lines] == "" do
      table.remove(block_lines)
    end
    return table.concat(block_lines, folded and " " or "\n")
  end

  parse_block = function(expected_indent)
    if pos > count then return nil end
    local first = entries[pos]
    if first.indent < expected_indent then
      return nil
    end

    local block_indent = first.indent
    local is_seq = first.text == "-" or first.text:match("^%-%s+") ~= nil

    if is_seq then
      local arr = {}
      while pos <= count do
        local e = entries[pos]
        if e.indent ~= block_indent then
          break
        end
        if not (e.text == "-" or e.text:match("^%-%s+")) then
          break
        end
        local rest = Utils.trim(e.text:sub(2))
        pos = pos + 1
        if rest == "" then
          if pos <= count and entries[pos].indent > block_indent then
            table.insert(arr, parse_block(entries[pos].indent))
          else
            table.insert(arr, nil)
          end
        else
          local c = find_mapping_colon(rest)
          if c then
            -- Sequence item is an inline mapping (`- name: id\n  in: path`)
            local item = {}
            local k_str = tostring(parse_scalar(rest:sub(1, c - 1)) or "")
            local v_raw = Utils.trim(rest:sub(c + 1))
            local item_indent = block_indent + 2
            if v_raw == "|" or v_raw == "|-" or v_raw == ">" or v_raw == ">-" then
              item[k_str] = collect_block_scalar(block_indent, v_raw:sub(1, 1) == ">")
            elseif v_raw == "" then
              if pos <= count and entries[pos].indent > item_indent then
                item[k_str] = parse_block(entries[pos].indent)
              elseif pos <= count and entries[pos].indent == item_indent and (entries[pos].text == "-" or entries[pos].text:match("^%-%s+")) then
                item[k_str] = parse_block(item_indent)
              else
                item[k_str] = {}
              end
            else
              item[k_str] = parse_scalar(v_raw)
            end

            -- Merge sibling keys belonging to this sequence mapping item
            while pos <= count and entries[pos].indent > block_indent do
              local sub = entries[pos]
              local sc = find_mapping_colon(sub.text)
              if not sc then break end
              local sk = tostring(parse_scalar(sub.text:sub(1, sc - 1)) or "")
              local sv = Utils.trim(sub.text:sub(sc + 1))
              local sub_ind = sub.indent
              pos = pos + 1
              if sv == "|" or sv == "|-" or sv == ">" or sv == ">-" then
                item[sk] = collect_block_scalar(sub_ind, sv:sub(1, 1) == ">")
              elseif sv == "" then
                if pos <= count and entries[pos].indent > sub_ind then
                  item[sk] = parse_block(entries[pos].indent)
                elseif pos <= count and entries[pos].indent == sub_ind and (entries[pos].text == "-" or entries[pos].text:match("^%-%s+")) then
                  item[sk] = parse_block(sub_ind)
                else
                  item[sk] = {}
                end
              else
                item[sk] = parse_scalar(sv)
              end
            end
            table.insert(arr, item)
          else
            table.insert(arr, parse_scalar(rest))
          end
        end
      end
      return arr
    end

    -- Mapping block
    local map = {}
    while pos <= count do
      local e = entries[pos]
      if e.indent < block_indent then
        break
      end
      if e.indent > block_indent then
        -- Unexpected deeper line; skip cleanly to avoid infinite loop
        pos = pos + 1
      else
        local c = find_mapping_colon(e.text)
        if not c then
          break
        end
        local k_raw = e.text:sub(1, c - 1)
        local k = tostring(parse_scalar(k_raw) or Utils.trim(k_raw))
        local v_raw = Utils.trim(e.text:sub(c + 1))
        pos = pos + 1

        if v_raw == "|" or v_raw == "|-" or v_raw == ">" or v_raw == ">-" then
          map[k] = collect_block_scalar(block_indent, v_raw:sub(1, 1) == ">")
        elseif v_raw == "" then
          if pos <= count and entries[pos].indent > block_indent then
            map[k] = parse_block(entries[pos].indent)
          elseif pos <= count and entries[pos].indent == block_indent and (entries[pos].text == "-" or entries[pos].text:match("^%-%s+")) then
            map[k] = parse_block(block_indent)
          else
            map[k] = {}
          end
        else
          map[k] = parse_scalar(v_raw)
        end
      end
    end
    return map
  end

  local ok, result = pcall(parse_block, entries[1].indent)
  if ok and type(result) == "table" then
    return result, nil
  end
  return nil, "failed to parse YAML: " .. tostring(result)
end

--- Decode a JSON or YAML OpenAPI specification string into a Lua table.
---@param content string
---@param opts? { force_lua?: boolean }
---@return table|nil data, string|nil err
function M.decode(content, opts)
  opts = opts or {}
  if type(content) ~= "string" or Utils.trim(content) == "" then
    return nil, "empty specification content"
  end

  local trimmed = Utils.trim(content)
  -- Strip optional UTF-8 BOM
  if trimmed:sub(1, 3) == "\239\187\191" then
    trimmed = Utils.trim(trimmed:sub(4))
  end

  -- 1. Fast path: JSON (valid YAML 1.2)
  if trimmed:sub(1, 1) == "{" or trimmed:sub(1, 1) == "[" then
    local ok, decoded = pcall(vim.json.decode, trimmed)
    if ok and type(decoded) == "table" then
      return decoded, nil
    end
    return nil, "invalid JSON specification: " .. tostring(decoded)
  end

  -- 2. Optional external YAML converter (yq / python3-yaml / ruby) for full YAML 1.2 coverage
  if not opts.force_lua then
    local backend = M.available_backend()
    local json_out = nil
    if backend == "yq" then
      json_out = vim.fn.system({ "yq", "-o=json", "." }, trimmed)
    elseif backend == "python3" then
      json_out = vim.fn.system({
        "python3",
        "-c",
        "import sys, yaml, json; print(json.dumps(yaml.safe_load(sys.stdin), default=str))",
      }, trimmed)
    elseif backend == "ruby" then
      json_out = vim.fn.system({
        "ruby",
        "-ryaml",
        "-rjson",
        "-rdate",
        "-e",
        "s = STDIN.read; d = begin; YAML.safe_load(s, permitted_classes: [Date, Time], aliases: true); rescue ArgumentError; YAML.safe_load(s); end; puts JSON.generate(d)",
      }, trimmed)
    end

    if json_out and vim.v.shell_error == 0 and Utils.trim(json_out) ~= "" then
      local ok, decoded = pcall(vim.json.decode, json_out)
      if ok and type(decoded) == "table" then
        return decoded, nil
      end
    end
  end

  -- 3. Pure-Lua OpenAPI YAML subset parser fallback (zero dependencies)
  return M.parse_lua_yaml(trimmed)
end

return M
