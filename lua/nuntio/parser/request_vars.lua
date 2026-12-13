local Grpc = require("nuntio.grpc")
local JsonPath = require("nuntio.parser.jsonpath")
local RequestId = require("nuntio.request_id")
local RequestIndex = require("nuntio.parser.request_index")
local Store = require("nuntio.store")
local Utils = require("nuntio.utils")

local M = {}

---@class NuntioChainContext
---@field responses table<string, table> Request name -> response (status, headers, body, json, cookies)
---@field requests table<string, table> Request name -> sent request (url, method, headers, body)
---@field owns table<string, boolean> Names resolved only from this context, never from Store

---@class NuntioRequestContext
---@field index table Shared semantic index for this source
---@field all_blocks NuntioBlock[]
---@field bufnr integer

--- Parse and resolve a request reference variable
--- e.g., "LOGIN.response.body.$.token"
---       "LOGIN.response.headers.Authorization"
---       "LOGIN.response.cookies.session.value"
---       "LOGIN.request.url"
---@param expr string
---@param chain_ctx? NuntioChainContext Isolated context (load test virtual users)
---@param request_ctx? NuntioRequestContext Document-scoped request declarations
---@return string|nil
function M.resolve(expr, chain_ctx, request_ctx)
  -- Lua patterns do not support (response|request) alternation
  local req_name, target = expr:match("^([%w_%-]+)%.response%.(.*)$")
  local part = "response"
  if not req_name then
    req_name, target = expr:match("^([%w_%-]+)%.request%.(.*)$")
    part = "request"
  end

  if not req_name or not target then
    return nil
  end

  local resp, sent
  if chain_ctx then
    -- Scenario steps must never fall back to another virtual user or document.
    if not (chain_ctx.owns and chain_ctx.owns[req_name]) then return nil end
    resp = chain_ctx.responses[req_name]
    sent = chain_ctx.requests[req_name]
  elseif request_ctx and request_ctx.index then
    local resolution = RequestIndex.resolve(request_ctx.index, req_name)
    if resolution.status ~= "resolved" then return nil end
    local request_ref = RequestId.from_block(
      resolution.declaration.block,
      request_ctx.bufnr,
      request_ctx.all_blocks,
      nil,
      request_ctx.source
    )
    resp = Store.find_semantic_response(request_ref)
    if resp then sent = resp.request_snapshot end
  else
    return nil
  end

  if part == "request" then
    if not sent then return nil end
    if target == "url" then
      return sent.url and tostring(sent.url) or nil
    elseif target == "method" then
      return sent.method and tostring(sent.method) or nil
    elseif target == "body" then
      return sent.body and tostring(sent.body) or nil
    elseif target:match("^headers") then
      local hname = target:gsub("^headers%.?", "")
      hname = hname:gsub("^%['(.*)'%]$", "%1"):gsub('^%["(.*)"%]$', "%1")
      if sent.metadata_entries then
        local found = nil
        for _, e in ipairs(sent.metadata_entries) do
          if type(e.name) == "string" and e.name:lower() == hname:lower() then
            found = tostring(e.value)
          end
        end
        if found ~= nil then return found end
      end
      if sent.headers then
        for k, v in pairs(sent.headers) do
          if k:lower() == hname:lower() then
            return tostring(v)
          end
        end
      end
    end
    return nil
  end

  -- part == "response"
  if not resp then return nil end

  if target == "status" then
    if Grpc.is_grpc(resp) then
      local code = resp.grpc_status ~= nil and resp.grpc_status or resp.status
      return resp.grpc_status_name or (code ~= nil and Grpc.code_name(code)) or resp.status_text
    end
    return resp.status ~= nil and tostring(resp.status) or nil
  elseif target:match("^body") then
    local path = target:gsub("^body%.?", "")
    if path == "" or path == "*" then
      return resp.body
    end
    if not path:match("^%$") then
      path = "$." .. path
    end
    local val = JsonPath.extract(resp.json or resp.body, path)
    if val ~= nil then
      if type(val) == "table" then
        return vim.json.encode(val)
      end
      return tostring(val)
    end
    return nil
  elseif target:match("^headers") then
    local hname = target:gsub("^headers%.?", "")
    hname = hname:gsub("^%['(.*)'%]$", "%1"):gsub('^%["(.*)"%]$', "%1")
    if Grpc.is_grpc(resp) then
      local found = Grpc.lookup_metadata(resp, hname)
      if found ~= nil then
        return tostring(found)
      end
      return nil
    end
    if resp.headers then
      for k, v in pairs(resp.headers) do
        if k:lower() == hname:lower() then
          return tostring(v)
        end
      end
    end
    return nil
  elseif target:match("^cookies") then
    local cookie_name, field = target:match("^cookies%.([%w_%-]+)%.?([%w_%-]*)$")
    if cookie_name and resp.cookies and resp.cookies[cookie_name] then
      local c = resp.cookies[cookie_name]
      if field == "" or field == "value" then
        return c.value or ""
      elseif c[field] ~= nil then
        return tostring(c[field])
      end
    end
    return nil
  end

  return nil
end

--- Extract all request names referenced in a text string
--- e.g., "{{create_session.response.body.$.id}}" -> {"create_session"}
---@param text? string
---@return string[]
function M.extract_dependencies(text)
  if not text or type(text) ~= "string" or text == "" then
    return {}
  end
  local seen = {}
  local list = {}
  for name in text:gmatch("{{%s*([%w_%-]+)%.response%.") do
    if not seen[name] then
      seen[name] = true
      table.insert(list, name)
    end
  end
  for name in text:gmatch("{{%s*([%w_%-]+)%.request%.") do
    if not seen[name] then
      seen[name] = true
      table.insert(list, name)
    end
  end
  return list
end

--- Extract all exported variables from a block (via # @env-json-key or # @env-header-key)
---@param block NuntioBlock
---@return table<string, { type: string, path: string }>
function M.get_exported_variables(block)
  local vars = {}
  if not block or not block.metadata then return vars end

  if block.metadata["env-json-key"] then
    for _, item in ipairs(block.metadata["env-json-key"]) do
      local var_name, path = item:match("^([%w_%-]+)%s*=?%s*(.*)$")
      if var_name and var_name ~= "" then
        vars[var_name] = { type = "json", path = Utils.trim(path or "") }
      end
    end
  end

  if block.metadata["env-header-key"] then
    for _, item in ipairs(block.metadata["env-header-key"]) do
      local var_name, header = item:match("^([%w_%-]+)%s*=?%s*(.*)$")
      if var_name and var_name ~= "" then
        vars[var_name] = { type = "header", path = Utils.trim(header or "") }
      end
    end
  end

  return vars
end

--- Build a map of exported variable name -> producer block from all_blocks
---@param all_blocks? NuntioBlock[]
---@return table<string, NuntioBlock>
local function build_producer_map(all_blocks)
  local map = {}
  if not all_blocks then return map end
  for _, b in ipairs(all_blocks) do
    local exported = M.get_exported_variables(b)
    for var_name, _ in pairs(exported) do
      map[var_name] = map[var_name] or {}
      table.insert(map[var_name], b)
    end
  end
  return map
end

local function block_texts(block, buffer_dir)
  local texts = { block.url or "", block.body or "" }
  for k, v in pairs(block.headers or {}) do
    table.insert(texts, tostring(k))
    table.insert(texts, tostring(v))
  end
  for _, value in pairs(block.variables or {}) do
    table.insert(texts, tostring(value))
  end
  for _, values in pairs(block.metadata or {}) do
    for _, value in ipairs(values) do table.insert(texts, tostring(value)) end
  end
  if block.body_file and block.body_file ~= "" and not block.body_file:match("^@") then
    local path = block.body_file
    if buffer_dir and not vim.fs.normalize(path):match("^/") then
      path = vim.fs.joinpath(buffer_dir, path)
    end
    local content = Utils.read_file(path)
    if content then table.insert(texts, content) end
  end
  for _, line in ipairs(Utils.split_lines(block.body or "")) do
    local raw, include = line:match("^<(@?)%s*(.-)$")
    if include and include ~= "" and raw ~= "@" then
      local path = include
      if buffer_dir and not vim.fs.normalize(path):match("^/") then
        path = vim.fs.joinpath(buffer_dir, path)
      end
      local content = Utils.read_file(path)
      if content then table.insert(texts, content) end
    end
  end
  return texts
end

local function nested_value(root, key)
  if type(root) ~= "table" then return nil end
  if root[key] ~= nil then return root[key] end
  local value = root
  for part in key:gmatch("[^%.]+") do
    if type(value) ~= "table" then return nil end
    value = value[part]
    if value == nil then return nil end
  end
  return value
end

local function variable_sources_for(block, context)
  context = context or {}
  local vars = {}
  for key, value in pairs(context.doc_vars or {}) do vars[key] = value end
  for key, value in pairs(context.shared_block and context.shared_block.variables or {}) do vars[key] = value end
  for key, value in pairs(block.variables or {}) do vars[key] = value end
  return {
    variables = vars,
    env = context.env_vars or {},
    globals = context.globals or Store.globals,
  }
end

local function resolve_plain_variable(name, sources)
  if sources.variables and sources.variables[name] ~= nil then return sources.variables[name] end
  if sources.env then
    local value = nested_value(sources.env, name)
    if value ~= nil then return value end
  end
  if sources.globals then
    local value = nested_value(sources.globals, name)
    if value ~= nil then return value end
  end
end

--- Find syntactic request references in every interpolated block context.
---@param block NuntioBlock
---@param buffer_dir? string
---@return { name: string, expression: string }[]
function M.get_request_references(block, buffer_dir, shared_block, variable_context)
  local refs, seen = {}, {}
  local texts = block_texts(block, buffer_dir)
  if shared_block and shared_block ~= block then
    vim.list_extend(texts, block_texts(shared_block, buffer_dir))
  end
  local sources = variable_sources_for(block, variable_context)
  local function scan(text, resolving, depth)
    if type(text) ~= "string" or depth > 12 then return end
    for raw in text:gmatch("{{%s*(.-)%s*}}") do
      local expression = vim.trim(raw)
      local name = expression:match("^([%w_%-]+)%.response%.")
        or expression:match("^([%w_%-]+)%.request%.")
      if name then
        if not seen[name] then
          seen[name] = true
          table.insert(refs, { name = name, expression = expression })
        end
      elseif not resolving[expression] then
        local value = resolve_plain_variable(expression, sources)
        if type(value) == "string" then
          resolving[expression] = true
          scan(value, resolving, depth + 1)
          resolving[expression] = nil
        end
      end
    end
  end
  for _, text in ipairs(texts) do scan(text, {}, 0) end
  return refs
end

--- Extract all request names referenced by a block (url, headers, body, body_file, variables)
---@param block NuntioBlock
---@param all_blocks? NuntioBlock[]|string
---@param buffer_dir? string
---@return string[]
function M.get_block_dependencies(block, all_blocks, buffer_dir)
  if type(all_blocks) == "string" and buffer_dir == nil then
    buffer_dir = all_blocks
    all_blocks = nil
  end

  local seen = {}
  local list = {}
  local producer_map = build_producer_map(all_blocks)

  local function add_dep(name)
    if name and name ~= "" and not seen[name] then
      seen[name] = true
      table.insert(list, name)
    end
  end

  local function add_from(text)
    if not text or type(text) ~= "string" or text == "" then return end
    for _, name in ipairs(M.extract_dependencies(text)) do
      add_dep(name)
    end
    for raw in text:gmatch("{{%s*([%w_%-]+)%s*}}") do
      local trimmed = vim.trim(raw)
      local producers = producer_map[trimmed]
      if producers and #producers == 1 and producers[1].name ~= block.name then
        add_dep(producers[1].name)
      end
    end
  end

  for _, text in ipairs(block_texts(block, buffer_dir)) do
    add_from(text)
  end

  return list
end

--- Resolve prerequisite execution order for a target block
--- Returns list of blocks to run prior to target_block, or nil and error message
---@param target_block NuntioBlock
---@param all_blocks NuntioBlock[]
---@param buffer_dir? string
---@return NuntioBlock[]|nil prereqs, string|nil err
function M.resolve_dependency_order(target_block, all_blocks, buffer_dir, request_ctx, shared_block, variable_context)
  local order = {}
  local visited = {}
  local in_order = {}

  request_ctx = request_ctx or {
    index = RequestIndex.build(all_blocks),
    all_blocks = all_blocks,
  }

  local function cached_response(block)
    if not request_ctx.bufnr then return nil end
    local ref = RequestId.from_block(block, request_ctx.bufnr, all_blocks, nil, request_ctx.source)
    return Store.find_semantic_response(ref)
  end

  local function ref_error(name, resolution)
    if resolution.status == "ambiguous" then
      local lines = {}
      for _, candidate in ipairs(resolution.candidates) do
        table.insert(lines, tostring(candidate.line))
      end
      return string.format("Ambiguous reference '%s': declared at lines %s.", name, table.concat(lines, " and "))
    end
    return string.format("Undefined request reference '%s': no matching request declaration exists in this document.", name)
  end

  local function dfs(block)
    if visited[block] == "visiting" then
      return false, string.format("circular dependency detected involving '%s'", block.name or ("line " .. tostring(block.start_line)))
    end
    if visited[block] == "visited" then
      return true
    end

    visited[block] = "visiting"

    local request_refs = M.get_request_references(block, buffer_dir, shared_block, variable_context)
    local direct_names = {}
    local function visit_dependency(name)
      local resolution = RequestIndex.resolve(request_ctx.index, name)
      if resolution.status ~= "resolved" then
        return false, ref_error(name, resolution)
      end
      local dep_block = resolution.declaration.block
      local ok, err = dfs(dep_block)
      if not ok then return false, err end

      if dep_block ~= block and not cached_response(dep_block) and not in_order[dep_block] then
        in_order[dep_block] = true
        table.insert(order, dep_block)
      end
      return true
    end

    for _, reference in ipairs(request_refs) do
      direct_names[reference.name] = true
      local ok, err = visit_dependency(reference.name)
      if not ok then return false, err end
    end

    for _, dependency in ipairs(M.get_block_dependencies(block, all_blocks, buffer_dir)) do
      if not direct_names[dependency] and Store.get_global(dependency) == nil then
        local ok, err = visit_dependency(dependency)
        if not ok then return false, err end
      end
    end

    visited[block] = "visited"
    return true
  end

  local ok, err = dfs(target_block)
  if not ok then
    return nil, err
  end

  return order, nil
end

--- Find all request variable references in a block
--- Returns table mapping req_name -> list of full expression strings
---@param block NuntioBlock
---@param all_blocks? NuntioBlock[]|string
---@param buffer_dir? string
---@return table<string, string[]> references
function M.get_block_variable_references(block, all_blocks, buffer_dir)
  if type(all_blocks) == "string" and buffer_dir == nil then
    buffer_dir = all_blocks
    all_blocks = nil
  end

  local refs = {}
  local producer_map = build_producer_map(all_blocks)

  local function add_ref(req_name, expr)
    if req_name and expr then
      refs[req_name] = refs[req_name] or {}
      if not vim.tbl_contains(refs[req_name], expr) then
        table.insert(refs[req_name], expr)
      end
    end
  end

  local function add_from(text)
    if not text or type(text) ~= "string" or text == "" then return end
    for raw in text:gmatch("{{%s*(.-)%s*}}") do
      local trimmed = vim.trim(raw)
      local req_name = trimmed:match("^([%w_%-]+)%.response%.") or trimmed:match("^([%w_%-]+)%.request%.")
      if req_name then
        add_ref(req_name, trimmed)
      else
        local producers = producer_map[trimmed]
        local prod_block = producers and #producers == 1 and producers[1] or nil
        local prod_info = Store.get_var_producer(trimmed)
        local prod_name = (prod_block and prod_block.name) or (prod_info and prod_info.req_name)
        if prod_name and prod_name ~= block.name then
          add_ref(prod_name, trimmed)
        end
      end
    end
  end

  for _, text in ipairs(block_texts(block, buffer_dir)) do
    add_from(text)
  end

  return refs
end

return M
