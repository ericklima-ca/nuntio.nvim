--- Usage index for editor completion: headers and query parameters that are
--- already used in the current document, in other loaded `.http` buffers of
--- the same workspace, and in requests sent from that workspace.
---
--- Scoping rules:
--- - Other buffers contribute only when they belong to the current buffer's
---   workspace (nearest `.git` / `http-client.env.json` root, else its
---   directory). Unnamed buffers only ever see their own content.
--- - Names may come from anywhere in that workspace, but values are offered
---   only from requests that target the same concrete API origin
---   (`scheme://host[:port]`) as the request being edited. A leading
---   `{{baseUrl}}` is resolved in its own document and environment, so two
---   files whose `{{BASE}}` points at different hosts never share values; when
---   an origin cannot be established, values are not reused at all.
--- - Query parameter names are kept exactly as written (case and
---   percent-encoding preserved) for lookup and insertion; only sensitivity
---   checks see the decoded form.
--- - Values of sensitive names are offered only when they consist entirely of
---   valid templates (`Bearer {{token}}`); credential-looking literals never.

local Document = require("nuntio.parser.document")
local Env = require("nuntio.env")
local Sensitive = require("nuntio.sensitive")
local Store = require("nuntio.store")
local Utils = require("nuntio.utils")

local M = {}

local MAX_VALUES = 20
local MAX_BUFFERS = 30
local ROOT_MARKERS = { ".git", "http-client.env.json", "http-client.private.env.json" }

--- Normalized absolute path of a buffer, or nil for unnamed/virtual buffers.
local function buffer_path(buf)
  local name = vim.api.nvim_buf_get_name(buf)
  if name == "" or name:match("^%a+://") then return nil end
  return vim.fs.normalize(vim.fn.fnamemodify(name, ":p"))
end

--- Workspace root used to scope learned names and values.
---@param bufnr integer
---@return string|nil root nil for unnamed buffers (current document only)
function M.workspace_root(bufnr)
  local path = buffer_path(bufnr)
  if not path then return nil end
  local dir = vim.fs.dirname(path)
  local found = vim.fs.find(ROOT_MARKERS, { upward = true, path = dir, limit = 1 })[1]
  return found and vim.fs.dirname(found) or dir
end

--- Whether `path` lies inside `root`.
---@param path? string
---@param root? string
---@return boolean
function M.in_workspace(path, root)
  if not path or path == "" or not root then return false end
  path = vim.fs.normalize(path)
  return path == root or path:sub(1, #root + 1) == root .. "/"
end

--- Concrete API origin of a URL: `scheme://host[:port]`, lowercased.
--- Templated, relative, or unparsable URLs have no origin.
---@param url? string
---@return string|nil
function M.origin_of(url)
  url = vim.trim(url or "")
  local origin = url:match("^(%a[%w+.-]*://[^/?#{}]+)")
  if not origin or origin:find("{{", 1, true) then return nil end
  -- A template inside the authority (`https://{{host}}`) cannot be compared
  local after = url:sub(#origin + 1, #origin + 2)
  if after == "{{" then return nil end
  return origin:lower()
end

--- Variable scope of a buffer for origin resolution, mirroring request
--- interpolation order: block variables, document variables, script globals,
--- then the buffer's active environment.
---@param buf integer
---@param doc_vars table<string, string>
---@return fun(name: string, block?: NuntioBlock): string|nil
function M.variable_lookup(buf, doc_vars)
  local env_vars
  return function(name, block)
    if block and block.variables and block.variables[name] ~= nil then return tostring(block.variables[name]) end
    if doc_vars and doc_vars[name] ~= nil then return tostring(doc_vars[name]) end
    local global = Store.get_global(name)
    if global ~= nil then return tostring(global) end
    if env_vars == nil then
      local path = buffer_path(buf)
      local dir = path and vim.fs.dirname(path) or vim.uv.cwd()
      local ok, resolved = pcall(Env.resolve, dir, buf)
      env_vars = ok and resolved or {}
    end
    local value = env_vars[name]
    return value ~= nil and tostring(value) or nil
  end
end

--- Resolve the concrete origin of a block's URL template, expanding leading
--- `{{variables}}` in the block's own document and environment.
---@param url? string
---@param lookup fun(name: string, block?: NuntioBlock): string|nil
---@param block? NuntioBlock
---@return string|nil
function M.resolve_origin(url, lookup, block)
  url = vim.trim(url or "")
  for _ = 1, 5 do
    local name, rest = url:match("^{{%s*([%w_%-%.]+)%s*}}(.*)$")
    if not name then break end
    local value = lookup(name, block)
    if value == nil then return nil end
    url = vim.trim(value) .. rest
  end
  return M.origin_of(url)
end

local function http_buffers(current, root)
  local list = { current }
  if not root then return list end
  for _, buf in ipairs(vim.api.nvim_list_bufs()) do
    if #list >= MAX_BUFFERS then break end
    if buf ~= current and vim.api.nvim_buf_is_loaded(buf) then
      local ok, is_http = pcall(Utils.is_http_document, buf)
      if ok and is_http and M.in_workspace(buffer_path(buf), root) then
        list[#list + 1] = buf
      end
    end
  end
  return list
end

--- Lookup key for a header name (header names are case-insensitive).
---@param name string
---@return string
function M.header_key(name)
  return name:lower()
end

--- Lookup key for a query parameter name: exactly as written, because query
--- names are case-sensitive and `a%26b` is not `a&b`.
---@param name string
---@return string
function M.query_key(name)
  return name
end

local function add(map, key_fn, name, value, origin_label, value_allowed)
  local key = key_fn(name)
  local entry = map[key]
  if not entry then
    entry = { name = name, decoded = Sensitive.percent_decode(name), values = {}, value_order = {}, origins = {}, count = 0 }
    map[key] = entry
  end
  entry.count = entry.count + 1
  entry.origins[origin_label] = true
  if value_allowed and value and Sensitive.is_safe_usage_value(entry.name, value)
    and not entry.values[value] and #entry.value_order < MAX_VALUES then
    entry.values[value] = origin_label
    entry.value_order[#entry.value_order + 1] = value
  end
end

--- Split the query component of a URL into `{ name, value }` pairs.
---@param url string
---@return { name: string, value: string|nil }[]
function M.query_pairs(url)
  local pairs_list = {}
  local query = (url or ""):match("%?([^#]*)")
  if not query then return pairs_list end
  for part in query:gmatch("[^&]+") do
    local name, value = part:match("^([^=]+)=(.*)$")
    if name then
      pairs_list[#pairs_list + 1] = { name = name, value = value }
    else
      pairs_list[#pairs_list + 1] = { name = part }
    end
  end
  return pairs_list
end

--- Iterate the parsed blocks of every in-scope buffer.
local function each_block(bufnr, lines, fn)
  local root = M.workspace_root(bufnr)
  for _, buf in ipairs(http_buffers(bufnr, root)) do
    local buf_lines = (buf == bufnr and lines) or vim.api.nvim_buf_get_lines(buf, 0, -1, false)
    local ok, blocks, doc_vars = pcall(Document.parse_document, buf_lines)
    if ok then
      local lookup = M.variable_lookup(buf, doc_vars)
      for _, block in ipairs(blocks or {}) do
        fn(block, buf == bufnr and "document" or "workspace", buf == bufnr, lookup)
      end
    end
  end
  return root
end

--- Collect header names (workspace) and values (same API origin).
---@param bufnr integer
---@param lines? string[] Current buffer lines (avoids re-reading)
---@param origin? string Concrete API origin of the request being edited (see `current_origin`)
---@return table<string, table> map header_key -> { name, decoded, values, value_order, origins, count }
function M.headers(bufnr, lines, origin)
  local map = {}
  each_block(bufnr, lines, function(block, label, is_current, lookup)
    -- Shared-block headers apply to their own document only
    local allowed
    if block.is_shared then
      allowed = is_current and origin ~= nil
    else
      allowed = origin ~= nil and M.resolve_origin(block.url, lookup, block) == origin
    end
    for _, h in ipairs(block.headers_list or {}) do
      if h.name and h.name ~= "" then add(map, M.header_key, h.name, Utils.trim(h.value or ""), label, allowed) end
    end
  end)
  return map
end

--- Collect query parameter names (workspace) and values (same API origin),
--- including URLs sent during this session from requests in the workspace.
---@param bufnr integer
---@param lines? string[]
---@param origin? string Concrete API origin of the request being edited
---@return table<string, table> map query_key -> entry
function M.query_params(bufnr, lines, origin)
  local map = {}
  local root = each_block(bufnr, lines, function(block, label, _, lookup)
    local allowed = origin ~= nil and M.resolve_origin(block.url, lookup, block) == origin
    for _, p in ipairs(M.query_pairs(block.url)) do add(map, M.query_key, p.name, p.value, label, allowed) end
  end)

  local current_source = require("nuntio.request_id").source_for_buffer(bufnr)
  for i = #Store.history, 1, -1 do
    local resp = Store.history[i]
    local ref = resp.request_ref
    local in_scope = ref and (ref.source_key == current_source or M.in_workspace(ref.filepath, root))
    if in_scope then
      -- The sent URL is already resolved: its origin is the one actually contacted
      local snapshot = resp.request_snapshot
      local url = (snapshot and snapshot.url) or resp.url
      local same_origin = origin ~= nil and M.origin_of(url) == origin
      -- Sent URLs are resolved: a value is reused only when the request template
      -- held it as a literal, so resolved variables and secrets never resurface
      local literal = {}
      for _, p in ipairs(M.query_pairs(ref.raw_url)) do
        if p.value and not p.value:find("{{", 1, true) then literal[M.query_key(p.name)] = p.value end
      end
      for _, p in ipairs(M.query_pairs(url)) do
        add(map, M.query_key, p.name, p.value, "history", same_origin and literal[M.query_key(p.name)] == p.value)
      end
    end
  end
  return map
end

--- Concrete origin of the request at `lnum` in the current buffer.
---@param bufnr integer
---@param lines string[]
---@param lnum integer 0-based
---@return string|nil
function M.current_origin(bufnr, lines, lnum)
  local blocks, doc_vars = Document.parse_document(lines)
  local block = Document.get_block_at_line(blocks, lnum + 1)
  if not block or block.is_shared then return nil end
  return M.resolve_origin(block.url, M.variable_lookup(bufnr, doc_vars), block)
end

local ORIGIN_LABEL = { document = "this document", workspace = "workspace .http files", history = "sent requests" }

--- Human-readable origin summary for an entry or value.
---@param origins table<string, boolean>|string
---@return string
function M.describe_origin(origins)
  if type(origins) == "string" then return ORIGIN_LABEL[origins] or origins end
  local labels = {}
  for _, key in ipairs({ "document", "workspace", "history" }) do
    if origins[key] then labels[#labels + 1] = ORIGIN_LABEL[key] end
  end
  return table.concat(labels, ", ")
end

return M
