--- Response-aware completion for the in-process LSP.
---
--- Connects the structural JSON completion engine (shared with the live filter)
--- to the request editor: `# @assert` expressions and `{{name.response.*}}`
--- chaining references are completed from the latest response of the exact
--- semantic request declaration. Historical name, fingerprint, or position
--- heuristics are never used: when no response matches the strict identity,
--- only static suggestions are produced.

local Assertions = require("nuntio.assertions")
local Config = require("nuntio.config")
local Grpc = require("nuntio.grpc")
local JsonCompletion = require("nuntio.parser.json_completion")
local JsonPath = require("nuntio.parser.jsonpath")
local RequestId = require("nuntio.request_id")
local RequestIndex = require("nuntio.parser.request_index")
local Sensitive = require("nuntio.sensitive")
local Sources = require("nuntio.lsp.sources")
local Store = require("nuntio.store")

local M = {}

local JSON_KIND = {
  object = Sources.kinds.Struct,
  array = Sources.kinds.Enum,
  string = Sources.kinds.Field,
  number = Sources.kinds.Field,
  boolean = Sources.kinds.Field,
  null = Sources.kinds.Field,
  mixed = Sources.kinds.Field,
}

local function completion_settings()
  local filter_cfg = Config.get().filter or {}
  return filter_cfg.completion or {}
end

--- 0-based end column of the token that continues at `col`: the cursor
--- column plus the run of `class` characters following it on the line.
---@param line string
---@param col integer 0-based cursor column
---@param class string Lua pattern character class, e.g. "%S" or "[%w_%-]"
---@return integer
local function token_end(line, col, class)
  local suffix = line:sub(col + 1):match("^" .. class .. "*") or ""
  return col + #suffix
end
M.token_end = token_end

local function text_edit_item(label, kind, detail, doc, new_text, lnum, start_col, end_col, extra)
  local item = {
    label = label,
    kind = kind,
    detail = detail or "",
    filterText = new_text,
    textEdit = {
      newText = new_text,
      range = {
        start = { line = lnum, character = start_col },
        ["end"] = { line = lnum, character = end_col },
      },
    },
  }
  if doc and doc ~= "" then
    item.documentation = { kind = "markdown", value = doc }
  end
  for k, v in pairs(extra or {}) do item[k] = v end
  return item
end

--- Latest response for one exact request declaration (strict semantic identity).
---@param bufnr integer
---@param blocks NuntioBlock[]
---@param block NuntioBlock|nil
---@return NuntioStoredResponse|nil
function M.response_for_block(bufnr, blocks, block)
  if not block or block.is_shared or block.is_plan then return nil end
  local ref = RequestId.from_block(block, bufnr, blocks)
  local resp = Store.find_semantic_response(ref)
  return resp
end

--- Latest response for a uniquely resolved request name in this document.
---@param bufnr integer
---@param blocks NuntioBlock[]
---@param name string
---@return NuntioStoredResponse|nil resp, string status "resolved"|"ambiguous"|"undefined"
function M.response_for_name(bufnr, blocks, name)
  local index = RequestIndex.build(blocks, RequestId.source_for_buffer(bufnr))
  local resolution = RequestIndex.resolve(index, name)
  if resolution.status ~= "resolved" then return nil, resolution.status end
  return M.response_for_block(bufnr, blocks, resolution.declaration.block), "resolved"
end

--- Parsed structural tree for a stored response, honoring filter completion limits.
---@param resp NuntioStoredResponse|nil
---@return NuntioJsonNode|nil
function M.tree_for(resp)
  if not resp or type(resp.body) ~= "string" or resp.body == "" then return nil end
  local cfg = completion_settings()
  if cfg.enabled == false then return nil end
  if #resp.body > (cfg.max_response_bytes or 262144) then return nil end
  return JsonCompletion.get_tree(resp.body, resp.id or tostring(resp))
end

--- Convert structural JSON candidates into LSP items replacing a byte range of
--- the current line.
---@param tree NuntioJsonNode
---@param expression string JSONPath expression typed so far (starting with `$`)
---@param cursor_in_expr integer 0-based cursor offset inside `expression`
---@param lnum integer 0-based line
---@param line_offset integer 0-based column where `expression` begins on the line
---@param prefix_text? string Text prepended to every inserted value
---@param line? string Full line text: the replacement then also covers the rest
---  of the key or index under the cursor, so completing inside an existing path
---  never leaves a stale suffix behind
---@return table[]
function M.json_path_items(tree, expression, cursor_in_expr, lnum, line_offset, prefix_text, line)
  local cfg = completion_settings()
  local result = JsonCompletion.complete({
    tree = tree,
    expression = expression,
    cursor_col = cursor_in_expr,
    dialect = "jsonpath",
    max_items = cfg.max_items or 50,
    max_array_samples = cfg.max_array_samples or 100,
    show_value_previews = cfg.show_value_previews ~= false,
    mask_sensitive_values = cfg.mask_sensitive_values ~= false,
    preview_max_length = cfg.preview_max_length or 48,
  })
  local replace_end = line_offset + result.replace_end
  if line and result.replace_end == cursor_in_expr then
    local class = result.status == "indices" and "[%d%]]" or "[%w_%-]"
    replace_end = token_end(line, line_offset + cursor_in_expr, class)
  end
  local items = {}
  for idx, candidate in ipairs(result.candidates) do
    local detail = candidate.detail or ""
    if candidate.preview and candidate.preview ~= "" then
      detail = detail .. "  " .. candidate.preview
    end
    local doc = candidate.documentation and ("`" .. candidate.documentation .. "`") or nil
    items[#items + 1] = text_edit_item(
      candidate.label,
      JSON_KIND[candidate.kind] or Sources.kinds.Field,
      detail,
      doc,
      (prefix_text or "") .. candidate.insert_text,
      lnum,
      line_offset + result.replace_start,
      replace_end,
      { sortText = string.format("%04d", idx) }
    )
  end
  return items
end

--- Root-level properties rendered as complete `$.key` paths replacing
--- `[start_col, end_col)` (used when only `$` or nothing has been typed yet).
---@param tree NuntioJsonNode
---@param lnum integer
---@param start_col integer
---@param end_col integer
---@return table[]
function M.root_items(tree, lnum, start_col, end_col)
  local items = M.json_path_items(tree, "$.", 2, lnum, 0, nil)
  for _, item in ipairs(items) do
    item.textEdit.newText = "$" .. item.textEdit.newText
    item.textEdit.range.start.character = start_col
    item.textEdit.range["end"].character = end_col
    item.filterText = item.textEdit.newText
  end
  return items
end

--- Header names present in a stored response.
---@param resp NuntioStoredResponse|nil
---@return string[]
local function response_header_names(resp)
  if Grpc.is_grpc(resp) then
    local seen, names = {}, {}
    local function collect(entries)
      if type(entries) ~= "table" then return end
      if vim.islist(entries) then
        for _, e in ipairs(entries) do
          if type(e) == "table" and type(e.name) == "string" and not seen[e.name:lower()] then
            seen[e.name:lower()] = true
            names[#names + 1] = e.name
          end
        end
      else
        for k in pairs(entries) do
          local s = tostring(k)
          if not seen[s:lower()] then
            seen[s:lower()] = true
            names[#names + 1] = s
          end
        end
      end
    end
    collect(resp.initial_metadata)
    collect(resp.trailers)
    if #names == 0 then collect(resp.headers) end
    table.sort(names, function(a, b) return a:lower() < b:lower() end)
    return names
  end
  local names = {}
  for k in pairs((resp and resp.headers) or {}) do names[#names + 1] = tostring(k) end
  table.sort(names, function(a, b) return a:lower() < b:lower() end)
  return names
end

local function header_value(resp, name)
  if Grpc.is_grpc(resp) then
    return Grpc.lookup_metadata(resp, name)
  end
  local want = name:lower()
  for k, v in pairs((resp and resp.headers) or {}) do
    if tostring(k):lower() == want then return v end
  end
end

local function masked_preview(name, value)
  if value == nil then return "" end
  if Sensitive.is_sensitive_name(name) then return "[masked]" end
  local s = tostring(value)
  if #s > 48 then s = s:sub(1, 45) .. "..." end
  return s
end

---------------------------------------------------------------------------
-- Chained response references: {{name.response.<target>
---------------------------------------------------------------------------

--- Complete `{{name.response...` / `{{name.request...` references with the
--- structure of the referenced request's actual latest response.
---@param bufnr integer
---@param blocks NuntioBlock[]
---@param line string
---@param lnum integer 0-based
---@param col integer 0-based cursor column
---@return table[]|nil items nil when the cursor is not inside a response reference
function M.chain_completions(bufnr, blocks, line, lnum, col)
  local prefix = line:sub(1, col)
  local open = prefix:match("^.*(){{")
  if not open then return nil end
  local inner = prefix:sub(open + 2)
  if inner:find("}", 1, true) then return nil end
  local lead = inner:match("^%s*")
  local name, rest = inner:sub(#lead + 1):match("^([%w_%-]+)%.response%.(.*)$")
  if not name then return nil end
  local rest_col = col - #rest -- 0-based column where the target begins

  local resp, status = M.response_for_name(bufnr, blocks, name)
  if status ~= "resolved" then return nil end

  -- {{name.response.body.<path>
  local body_path = rest:match("^body%.(.*)$")
  if body_path then
    local tree = M.tree_for(resp)
    if not tree then return {} end
    local path_col = col - #body_path
    if body_path == "" or body_path == "$" then
      return M.root_items(tree, lnum, path_col, token_end(line, col, "[%w_%-%$]"))
    end
    if body_path:sub(1, 1) == "$" then
      return M.json_path_items(tree, body_path, #body_path, lnum, path_col, nil, line)
    end
    -- `body.a.b` (implicit root): evaluate as `$.a.b`, aligning the virtual
    -- `$.` so that its `.` is the real separator after `body`.
    return M.json_path_items(tree, "$." .. body_path, #body_path + 2, lnum, path_col - 2, nil, line)
  end

  -- {{name.response.headers.<partial>
  local header_partial = rest:match("^headers%.([%w_%-]*)$")
  if header_partial then
    local items = {}
    local start_col = col - #header_partial
    local end_col = token_end(line, col, "[%w_%-]")
    for _, h in ipairs(response_header_names(resp)) do
      items[#items + 1] = text_edit_item(
        h, Sources.kinds.Property, "Response header  " .. masked_preview(h, header_value(resp, h)),
        nil, h, lnum, start_col, end_col)
    end
    return items
  end

  -- {{name.response.cookies.<partial>
  local cookie_partial = rest:match("^cookies%.([%w_%-]*)$")
  if cookie_partial then
    local items = {}
    local start_col = col - #cookie_partial
    local end_col = token_end(line, col, "[%w_%-]")
    local continues = line:sub(end_col + 1, end_col + 1) == "."
    local names = vim.tbl_keys((resp and resp.cookies) or {})
    table.sort(names)
    for _, c in ipairs(names) do
      items[#items + 1] = text_edit_item(c, Sources.kinds.Property, "Response cookie  [masked]", nil, continues and c or (c .. ".value"), lnum, start_col, end_col)
    end
    return items
  end

  -- {{name.response.<partial>
  if rest:match("^[%w_]*$") then
    local items = {}
    local targets = {
      { "body.$.", "Response body JSONPath" },
      { "headers.", "Response header" },
      { "cookies.", "Response cookie" },
      { "status", "HTTP status code" },
    }
    local end_col = token_end(line, col, "[%w_]")
    -- When a path already continues after the word (`bo|dy.$.id`), only the word is replaced
    local continues = line:sub(end_col + 1, end_col + 1) == "."
    for _, t in ipairs(targets) do
      local new_text = continues and t[1]:match("^[%w_]+") or t[1]
      items[#items + 1] = text_edit_item(t[1], Sources.kinds.Reference, t[2], nil, new_text, lnum, rest_col, end_col)
    end
    return items
  end

  return {}
end

---------------------------------------------------------------------------
-- Assertions: # @assert <subject> [arg] <op> <expected>
---------------------------------------------------------------------------

local SUBJECT_DOCS = {
  status = "Assert the HTTP status code, e.g. `status == 200`",
  header = "Assert a response header, e.g. `header Content-Type contains json`",
  body = "Assert the raw body or a JSONPath value, e.g. `body $.id exists`",
  duration = "Assert the response time in milliseconds, e.g. `duration < 500`",
}

local COMMON_RESPONSE_HEADERS = {
  "Content-Type", "Content-Length", "Cache-Control", "ETag", "Location",
  "Last-Modified", "Set-Cookie", "Content-Encoding", "Vary", "X-Request-Id",
}

local function operators_for(kind)
  if kind == "number" then
    return { "==", "!=", ">", ">=", "<", "<=", "exists", "!exists" }
  elseif kind == "string" then
    return { "==", "!=", "contains", "!contains", "matches", "exists", "!exists" }
  elseif kind == "array" or kind == "object" then
    return { "exists", "!exists", "contains", "!contains" }
  elseif kind == "boolean" or kind == "null" then
    return { "==", "!=", "exists", "!exists" }
  end
  return Assertions.operators
end

local function lua_kind(value)
  local t = type(value)
  if value == vim.NIL or value == Assertions.NULL then return "null" end
  if t == "table" then return vim.islist(value) and "array" or "object" end
  return t
end

local function literal(value)
  local kind = lua_kind(value)
  if kind == "array" or kind == "object" then return nil end
  return Assertions.encode_literal(value)
end

--- Resolve the actual value an assertion subject currently has.
local function actual_value(resp, subject, arg)
  if not resp then return nil, false end
  if subject == "status" then
    if Grpc.is_grpc(resp) then
      local code = resp.grpc_status ~= nil and resp.grpc_status or resp.status
      local name = resp.grpc_status_name or (code ~= nil and Grpc.code_name(code)) or resp.status_text
      return name or code, (name ~= nil or code ~= nil)
    end
    return resp.status, resp.status ~= nil
  end
  if subject == "duration" then return resp.time, resp.time ~= nil end
  if subject == "header" and arg then
    local v = header_value(resp, arg)
    return v, v ~= nil
  end
  if subject == "body" and arg then
    local source = resp.json
    if source == nil then
      local ok, decoded = pcall(vim.json.decode, resp.body or "")
      if not ok then return nil, false end
      source = decoded
    end
    local ok, value = pcall(JsonPath.extract, source, arg)
    if ok and value ~= nil then return value, true end
  end
  return nil, false
end

--- Complete an `# @assert` expression.
---@param bufnr integer
---@param blocks NuntioBlock[]
---@param block NuntioBlock|nil Block owning the assertion line
---@param line string
---@param lnum integer 0-based
---@param col integer 0-based cursor column
---@return table[]|nil items nil when the line is not an assertion
function M.assert_completions(bufnr, blocks, block, line, lnum, col)
  local prefix = line:sub(1, col)
  local expr_start = prefix:match("^%s*#%s*@assert()%s")
  if not expr_start then return nil end
  -- An open `{{` template takes precedence: variable and chaining completion handle it
  if prefix:match("{{[^}]*$") then return nil end
  local expr = prefix:sub(expr_start)
  local expr_col = expr_start - 1 -- 0-based column of expr start on the line

  local resp = M.response_for_block(bufnr, blocks, block)
  local items = {}

  local tokens, positions = {}, {}
  for pos, tok in expr:gmatch("()(%S+)") do
    tokens[#tokens + 1] = tok
    positions[#positions + 1] = pos
  end
  local typing = expr:sub(-1):match("%S") ~= nil -- cursor touches the last token
  local current = typing and tokens[#tokens] or ""
  local current_col = typing and (expr_col + positions[#positions] - 1) or col
  local done = typing and #tokens - 1 or #tokens -- completed tokens
  local end_col = token_end(line, col, "%S") -- replace the whole token under the cursor

  -- 1. Subject
  if done == 0 then
    for _, subject in ipairs(Assertions.subjects) do
      if subject:sub(1, #current) == current then
        items[#items + 1] = text_edit_item(subject, Sources.kinds.Keyword, "Assertion subject", SUBJECT_DOCS[subject], subject, lnum, current_col, end_col)
      end
    end
    return items
  end

  local subject = tokens[1]:lower()
  local op_index -- token index where the operator goes
  local arg
  if subject == "status" or subject == "duration" then
    op_index = 2
  elseif subject == "header" then
    op_index = 3
    arg = tokens[2]
    if done == 1 then
      local seen = {}
      for _, h in ipairs(response_header_names(resp)) do
        seen[h:lower()] = true
        items[#items + 1] = text_edit_item(h, Sources.kinds.Property, "Latest response  " .. masked_preview(h, header_value(resp, h)), nil, h, lnum, current_col, end_col, { sortText = "0" .. h:lower() })
      end
      for _, h in ipairs(COMMON_RESPONSE_HEADERS) do
        if not seen[h:lower()] then
          items[#items + 1] = text_edit_item(h, Sources.kinds.Property, "Response header", nil, h, lnum, current_col, end_col, { sortText = "1" .. h:lower() })
        end
      end
      return items
    end
  elseif subject == "body" then
    local second = tokens[2]
    local is_path = second and second:sub(1, 1) == "$"
    if done == 1 and (current == "" or current:sub(1, 1) == "$") then
      -- JSONPath argument (optional): structural completion from the latest response
      local tree = M.tree_for(resp)
      if tree then
        if current == "" or current == "$" then
          items = M.root_items(tree, lnum, current_col, token_end(line, col, "[%w_%-%$]"))
        else
          vim.list_extend(items, M.json_path_items(tree, current, #current, lnum, current_col, nil, line))
        end
      end
      if current == "" then
        for _, op in ipairs({ "contains", "!contains", "matches", "exists" }) do
          items[#items + 1] = text_edit_item(op, Sources.kinds.Operator, "Raw body operator", nil, op, lnum, current_col, end_col, { sortText = "z" .. op })
        end
      end
      return items
    end
    if is_path then
      op_index = 3
      arg = second
    else
      op_index = 2
    end
  else
    return items
  end

  local actual, has_actual = actual_value(resp, subject, arg)

  -- 2. Operator
  if done == op_index - 1 then
    local ops = (subject == "status" or subject == "duration") and operators_for("number")
      or (subject == "header" and operators_for("string"))
      or (has_actual and operators_for(lua_kind(actual)))
      or Assertions.operators
    for idx, op in ipairs(ops) do
      if op:sub(1, #current) == current then
        items[#items + 1] = text_edit_item(op, Sources.kinds.Operator, "Assertion operator", nil, op, lnum, current_col, end_col, { sortText = string.format("%02d", idx) })
      end
    end
    return items
  end

  -- 3. Expected value suggested from the latest response
  if done == op_index and has_actual then
    local op = tokens[op_index]
    if op == "exists" or op == "!exists" then return items end
    local sensitive = (subject == "header" and Sensitive.is_sensitive_name(arg))
      or (subject == "body" and Sensitive.is_sensitive_path(arg))
    if sensitive then return items end
    local value = literal(actual)
    if subject == "status" and Grpc.is_grpc(resp) and type(actual) == "string" then
      value = actual
    elseif subject == "duration" and type(actual) == "number" then
      -- Suggest a rounded budget above the observed latency rather than the exact value
      local budget = math.max(100, math.ceil(actual * 2 / 100) * 100)
      value = tostring(budget)
    end
    if value then
      -- The expected value is the remainder of the line
      local value_end = #(line:gsub("%s+$", ""))
      if value_end < col then value_end = col end
      items[#items + 1] = text_edit_item(value, Sources.kinds.Value, "Observed in latest response", nil, value, lnum, current_col, value_end)
    end
  end
  return items
end

return M
