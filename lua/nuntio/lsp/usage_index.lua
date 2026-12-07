--- Usage index for editor completion: headers and query parameters that are
--- already used in the current document, in other loaded `.http` buffers, and
--- in requests sent during this session.
---
--- Literal values of sensitive names (tokens, passwords, API keys, cookies) are
--- never suggested; only templated values such as `Bearer {{token}}` are.

local Document = require("nuntio.parser.document")
local Store = require("nuntio.store")
local Utils = require("nuntio.utils")

local M = {}

local MAX_VALUES = 20
local MAX_BUFFERS = 30

local function sensitive_name(name)
  return require("nuntio.lsp.response_completion").sensitive_name(name)
end

--- A literal value is only offered for sensitive names when it is a template.
local function safe_value(name, value)
  if value == nil or value == "" then return false end
  if sensitive_name(name) then return value:find("{{", 1, true) ~= nil end
  return true
end

local function http_buffers(current)
  local list = { current }
  for _, buf in ipairs(vim.api.nvim_list_bufs()) do
    if #list >= MAX_BUFFERS then break end
    if buf ~= current and vim.api.nvim_buf_is_loaded(buf) then
      local ok, is_http = pcall(Utils.is_http_document, buf)
      if ok and is_http then list[#list + 1] = buf end
    end
  end
  return list
end

local function add(map, name, value, origin)
  local key = name:lower()
  local entry = map[key]
  if not entry then
    entry = { name = name, values = {}, value_order = {}, origins = {}, count = 0 }
    map[key] = entry
  end
  entry.count = entry.count + 1
  entry.origins[origin] = true
  if value and safe_value(name, value) and not entry.values[value] and #entry.value_order < MAX_VALUES then
    entry.values[value] = origin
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

--- Collect header names and values.
---@param bufnr integer
---@param lines? string[] Current buffer lines (avoids re-reading)
---@return table<string, table> map lowercase name -> { name, values, value_order, origins, count }
function M.headers(bufnr, lines)
  local map = {}
  for _, buf in ipairs(http_buffers(bufnr)) do
    local buf_lines = (buf == bufnr and lines) or vim.api.nvim_buf_get_lines(buf, 0, -1, false)
    local origin = buf == bufnr and "document" or "workspace"
    local ok, blocks = pcall(Document.parse_document, buf_lines)
    if ok then
      for _, block in ipairs(blocks or {}) do
        for _, h in ipairs(block.headers_list or {}) do
          if h.name and h.name ~= "" then add(map, h.name, Utils.trim(h.value or ""), origin) end
        end
      end
    end
  end
  return map
end

--- Collect query parameter names and values from request URLs in loaded
--- documents and from URLs actually sent during this session.
---@param bufnr integer
---@param lines? string[]
---@return table<string, table>
function M.query_params(bufnr, lines)
  local map = {}
  for _, buf in ipairs(http_buffers(bufnr)) do
    local buf_lines = (buf == bufnr and lines) or vim.api.nvim_buf_get_lines(buf, 0, -1, false)
    local origin = buf == bufnr and "document" or "workspace"
    local ok, blocks = pcall(Document.parse_document, buf_lines)
    if ok then
      for _, block in ipairs(blocks or {}) do
        for _, p in ipairs(M.query_pairs(block.url)) do add(map, p.name, p.value, origin) end
      end
    end
  end
  for i = #Store.history, 1, -1 do
    local snapshot = Store.history[i].request_snapshot
    local url = (snapshot and snapshot.url) or Store.history[i].url
    for _, p in ipairs(M.query_pairs(url)) do add(map, p.name, p.value, "history") end
  end
  return map
end

local ORIGIN_LABEL = { document = "this document", workspace = "open .http buffers", history = "sent requests" }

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
