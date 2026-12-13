--- Request header checks shared by diagnostics and code actions:
--- repeated singleton headers and JSON bodies without a `Content-Type`.

local Grpc = require("nuntio.grpc")
local Sources = require("nuntio.lsp.sources")

local M = {}

--- Repeated singleton headers within one block.
---@param block NuntioBlock
---@return { header: table, first: table, conflicting: boolean }[]
function M.duplicate_singletons(block)
  if Grpc.is_grpc(block) then
    return {}
  end
  local first_seen, issues = {}, {}
  for _, h in ipairs(block.headers_list or {}) do
    local key = (h.name or ""):lower()
    if Sources.singleton_headers[key] and h.line then
      local first = first_seen[key]
      if first then
        issues[#issues + 1] = { header = h, first = first, conflicting = first.value ~= h.value }
      else
        first_seen[key] = h
      end
    end
  end
  return issues
end

local function has_header(block, name)
  for _, h in ipairs((block and block.headers_list) or {}) do
    if (h.name or ""):lower() == name then return true end
  end
  return false
end

--- Whether a block sends an inline JSON body with no `Content-Type` header
--- (neither its own nor one inherited from a `### Shared` block).
---@param block NuntioBlock
---@param blocks NuntioBlock[]
---@return boolean
function M.missing_json_content_type(block, blocks)
  if not block or block.is_shared or block.is_plan or Grpc.is_grpc(block) then return false end
  if block.body_file and block.body_file ~= "" then return false end
  local body = vim.trim(block.body or "")
  local first, last = body:sub(1, 1), body:sub(-1)
  if not ((first == "{" and last == "}") or (first == "[" and last == "]")) then return false end
  if has_header(block, "content-type") then return false end
  for _, other in ipairs(blocks or {}) do
    if other.is_shared and has_header(other, "content-type") then return false end
  end
  return true
end

--- 0-based line where a new header should be inserted (after the last header,
--- or right after the request line).
---@param block NuntioBlock
---@param lines string[]
---@return integer
function M.header_insert_line(block, lines)
  local last = block.icon_line or block.start_line
  -- Skip multi-line URL continuations (`/path`, `?query`, `&param`)
  while lines[last + 1] and vim.trim(lines[last + 1]):match("^[/?&]") do last = last + 1 end
  for _, h in ipairs(block.headers_list or {}) do
    if h.line and h.line > last then last = h.line end
  end
  return last -- 1-based line of the anchor == 0-based index of the following line
end

return M
