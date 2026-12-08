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
---   (`scheme://host[:port]`) as the request being edited. URLs are
---   interpolated with the same variable precedence as request execution
---   (`Request.merge_variables` + `Vars.interpolate`), so two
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

--- Resolve symlinked prefixes via the nearest existing ancestor so unsaved paths
--- under symlinked roots (e.g. macOS `/var` -> `/private/var`) compare consistently.
local function canonicalize_path(path)
  if not path or path == "" then return path end
  path = vim.fs.normalize(path)
  local real = vim.uv.fs_realpath(path)
  if real then return vim.fs.normalize(real) end
  local tail = {}
  local curr = path
  while curr and curr ~= "" do
    local parent = vim.fs.dirname(curr)
    if not parent or parent == curr then break end
    table.insert(tail, 1, vim.fs.basename(curr))
    local parent_real = vim.uv.fs_realpath(parent)
    if parent_real then
      return vim.fs.normalize(vim.fs.joinpath(parent_real, table.concat(tail, "/")))
    end
    curr = parent
  end
  return path
end

--- Normalized absolute path of a buffer, or nil for unnamed/virtual buffers.
local function buffer_path(buf)
  local name = vim.api.nvim_buf_get_name(buf)
  if name == "" or name:match("^%a+://") then return nil end
  return canonicalize_path(vim.fn.fnamemodify(name, ":p"))
end

--- Workspace root used to scope learned names and values.
---@param bufnr integer
---@return string|nil root nil for unnamed buffers (current document only)
function M.workspace_root(bufnr)
  local path = buffer_path(bufnr)
  if not path then return nil end
  local dir = vim.fs.dirname(path)
  local found = vim.fs.find(ROOT_MARKERS, { upward = true, path = dir, limit = 1 })[1]
  return canonicalize_path(found and vim.fs.dirname(found) or dir)
end

--- Whether `path` lies inside `root`.
---@param path? string
---@param root? string
---@return boolean
function M.in_workspace(path, root)
  if not path or path == "" or not root then return false end
  path = canonicalize_path(path)
  root = canonicalize_path(root)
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

--- Variable scope of one document for origin resolution: its document
--- variables, its `### Shared` block, and (lazily) its active environment.
---@param buf integer
---@param blocks NuntioBlock[]
---@param doc_vars? table<string, string>
---@return table scope
function M.variable_scope(buf, blocks, doc_vars)
  local scope = { doc_vars = doc_vars or {}, shared_block = Document.find_shared_block(blocks) }
  function scope.env()
    if scope.env_vars == nil then
      local path = buffer_path(buf)
      local dir = path and vim.fs.dirname(path) or vim.uv.cwd()
      local ok, resolved = pcall(Env.resolve, dir, buf)
      scope.env_vars = ok and resolved or {}
    end
    return scope.env_vars
  end
  return scope
end

--- Concrete origin of a block's URL, interpolated exactly as request execution
--- does (`Request.merge_variables` precedence, then `Vars.interpolate` with the
--- document's environment, globals and dynamic variables). Unresolved
--- templates leave no concrete origin.
---@param block NuntioBlock
---@param scope table From `variable_scope`
---@return string|nil
function M.resolve_origin(block, scope)
  local url = vim.trim(block.url or "")
  if not url:find("{{", 1, true) then return M.origin_of(url) end
  local merged = require("nuntio.request").merge_variables(block, scope.doc_vars, scope.shared_block)
  local ok, resolved = pcall(require("nuntio.parser.vars").interpolate, url, merged, scope.env())
  if not ok or type(resolved) ~= "string" then return nil end
  return M.origin_of(resolved)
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
      local scope = M.variable_scope(buf, blocks, doc_vars)
      for _, block in ipairs(blocks or {}) do
        fn(block, buf == bufnr and "document" or "workspace", buf == bufnr, scope)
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
  each_block(bufnr, lines, function(block, label, is_current, scope)
    -- Shared-block headers apply to their own document only
    local allowed
    if block.is_shared then
      allowed = is_current and origin ~= nil
    else
      allowed = origin ~= nil and M.resolve_origin(block, scope) == origin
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
  local root = each_block(bufnr, lines, function(block, label, _, scope)
    local allowed = origin ~= nil and M.resolve_origin(block, scope) == origin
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
  return M.resolve_origin(block, M.variable_scope(bufnr, blocks, doc_vars))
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
