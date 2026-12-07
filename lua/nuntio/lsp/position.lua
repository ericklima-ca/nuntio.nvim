--- LSP position-encoding conversion.
---
--- Providers work with 0-based UTF-8 byte columns. The protocol default is
--- UTF-16 code units, so unless UTF-8 was negotiated, incoming positions and
--- outgoing ranges are converted here. Pure Lua: independent of the
--- `vim.str_byteindex` signature, which differs between Neovim releases.

local M = {}

--- Byte length of the UTF-8 sequence starting with `byte` (1 for invalid bytes).
local function seq_len(byte)
  if byte >= 0xF0 and byte <= 0xF4 then return 4 end
  if byte >= 0xE0 then return 3 end
  if byte >= 0xC2 and byte < 0xE0 then return 2 end
  return 1
end

--- Convert a code-unit offset in `encoding` to a 0-based byte column.
--- Offsets past the end clamp to the line length; an offset inside a
--- surrogate pair or character rounds to the start of the next character.
---@param line string
---@param index integer
---@param encoding "utf-8"|"utf-16"|"utf-32"
---@return integer
function M.to_byte(line, index, encoding)
  if encoding == "utf-8" or not index then return math.min(index or 0, #line) end
  local pos, units = 1, 0
  while pos <= #line and units < index do
    local len = seq_len(line:byte(pos))
    if pos + len - 1 > #line then len = 1 end
    units = units + ((encoding == "utf-16" and len == 4) and 2 or 1)
    pos = pos + len
  end
  return pos - 1
end

--- Convert a 0-based byte column to a code-unit offset in `encoding`.
---@param line string
---@param col integer
---@param encoding "utf-8"|"utf-16"|"utf-32"
---@return integer
function M.from_byte(line, col, encoding)
  if encoding == "utf-8" or not col then return col end
  col = math.min(col, #line)
  local pos, units = 1, 0
  while pos <= col do
    local len = seq_len(line:byte(pos))
    if pos + len - 1 > #line then len = 1 end
    units = units + ((encoding == "utf-16" and len == 4) and 2 or 1)
    pos = pos + len
  end
  return units
end

--- Choose the position encoding from `initialize` params. UTF-8 is used only
--- when the client both supports it and asked for it through
--- `initializationOptions` (Nuntio's own attach does); otherwise the protocol
--- default UTF-16 applies, so any client stays consistent with the server.
---@param params table
---@return "utf-8"|"utf-16"
function M.negotiate(params)
  local opts = params and params.initializationOptions
  if type(opts) == "table" and opts.position_encoding == "utf-8" then
    return "utf-8"
  end
  return "utf-16"
end

--- Convert every `{ start, end }` range in a result tree from byte columns.
---@param value any Result table (completion list, locations, code actions)
---@param get_line fun(lnum: integer): string
---@param encoding string
---@return any
function M.convert_ranges(value, get_line, encoding)
  if encoding == "utf-8" or type(value) ~= "table" then return value end
  local seen = {}
  local function visit(t)
    if seen[t] then return end
    seen[t] = true
    if type(t.start) == "table" and type(t["end"]) == "table"
      and type(t.start.line) == "number" and type(t.start.character) == "number" then
      for _, p in ipairs({ t.start, t["end"] }) do
        p.character = M.from_byte(get_line(p.line), p.character, encoding)
      end
      return
    end
    for _, v in pairs(t) do
      if type(v) == "table" then visit(v) end
    end
  end
  visit(value)
  return value
end

return M
