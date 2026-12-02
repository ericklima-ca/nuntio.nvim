local M = {}

--- Trim leading and trailing whitespace
---@param s string
---@return string
function M.trim(s)
  if not s then return "" end
  return (s:gsub("^%s*(.-)%s*$", "%1"))
end

--- Split string by delimiter
---@param str string
---@param sep string
---@return string[]
function M.split(str, sep)
  if sep == "" then
    local res = {}
    for i = 1, #str do
      res[#res + 1] = str:sub(i, i)
    end
    return res
  end
  local res = {}
  local pattern = string.format("([^%s]+)", sep)
  for match in str:gmatch(pattern) do
    table.insert(res, match)
  end
  return res
end

--- Split lines preserving empty lines
---@param str? string
---@return string[]
function M.split_lines(str)
  if not str or str == "" then return {} end
  str = tostring(str):gsub("\r\n", "\n"):gsub("\r", "\n")
  local lines = {}
  local start = 1
  while true do
    local s, e = str:find("\n", start, true)
    if not s then
      table.insert(lines, str:sub(start))
      break
    end
    table.insert(lines, str:sub(start, s - 1))
    start = e + 1
  end
  return lines
end

--- Find a file in current or parent directories
---@param filename string
---@param start_dir? string
---@return string|nil
function M.find_in_parents(filename, start_dir)
  local current = start_dir or vim.fn.expand("%:p:h")
  if not current or current == "" then
    current = vim.uv.cwd()
  end
  current = vim.fs.normalize(current)

  while current and current ~= "" do
    local candidate = vim.fs.joinpath(current, filename)
    if vim.uv.fs_stat(candidate) then
      return candidate
    end
    local parent = vim.fs.dirname(current)
    if not parent or parent == current then
      break
    end
    current = parent
  end
  return nil
end

--- Read entire file
---@param path string
---@return string|nil
function M.read_file(path)
  local f = io.open(path, "r")
  if not f then return nil end
  local content = f:read("*a")
  f:close()
  return content
end

--- Write file contents
---@param path string
---@param content string
---@return boolean
function M.write_file(path, content)
  local dir = vim.fs.dirname(path)
  if dir and not vim.uv.fs_stat(dir) then
    vim.fn.mkdir(dir, "p")
  end
  local f = io.open(path, "w")
  if not f then return false end
  f:write(content)
  f:close()
  return true
end

--- Safe JSON decode
---@param str string
---@return any|nil, string|nil
function M.json_decode(str)
  if not str or str == "" then return nil, "empty string" end
  local ok, res = pcall(vim.json.decode, str)
  if ok then return res, nil end
  return nil, res
end

--- Skip JSON whitespace characters (space, tab, LF, CR)
---@param str string
---@param pos integer
---@param len integer
---@return integer
local function skip_json_ws(str, pos, len)
  while pos <= len do
    local b = str:byte(pos)
    if b == 32 or b == 9 or b == 10 or b == 13 then
      pos = pos + 1
    else
      break
    end
  end
  return pos
end

--- Lossless JSON pretty-printer that reformats whitespace only.
--- Never decodes/re-encodes values, preserving key order, 64-bit integer precision,
--- numeric lexical form (e.g. 1.00, 1e-5), null literals, and RFC 8259 string escapes.
--- Safely returns `str` unchanged if it is not valid JSON.
---@param str string
---@param indent_unit? string Defaults to two spaces ("  ")
---@return string
function M.format_json(str, indent_unit)
  if type(str) ~= "string" or str == "" then
    return str or ""
  end

  -- Validate JSON syntax without using the decoded Lua representation
  local ok = pcall(vim.json.decode, str)
  if not ok then
    return str
  end

  indent_unit = indent_unit or "  "
  local n = #str
  local i = 1
  local depth = 0
  local out = {}
  local out_n = 0
  local indent_cache = { [0] = "" }

  local function get_indent(d)
    local cached = indent_cache[d]
    if not cached then
      cached = string.rep(indent_unit, d)
      indent_cache[d] = cached
    end
    return cached
  end

  local function emit(s)
    out_n = out_n + 1
    out[out_n] = s
  end

  while i <= n do
    i = skip_json_ws(str, i, n)
    if i > n then
      break
    end

    local b = str:byte(i)
    if b == 34 then -- '"' JSON string literal (copied verbatim)
      local j = i + 1
      while j <= n do
        local s = str:find('["\\]', j)
        if not s then
          return str
        end
        if str:byte(s) == 92 then -- '\'
          j = s + 2
        else
          emit(str:sub(i, s))
          i = s + 1
          break
        end
      end
    elseif b == 123 or b == 91 then -- '{' or '['
      local close_b = (b == 123) and 125 or 93
      local next_i = skip_json_ws(str, i + 1, n)
      if next_i <= n and str:byte(next_i) == close_b then
        emit(b == 123 and "{}" or "[]")
        i = next_i + 1
      else
        depth = depth + 1
        emit((b == 123 and "{\n" or "[\n") .. get_indent(depth))
        i = i + 1
      end
    elseif b == 125 or b == 93 then -- '}' or ']'
      depth = math.max(0, depth - 1)
      emit("\n" .. get_indent(depth) .. (b == 125 and "}" or "]"))
      i = i + 1
    elseif b == 58 then -- ':'
      emit(": ")
      i = i + 1
    elseif b == 44 then -- ','
      emit(",\n" .. get_indent(depth))
      i = i + 1
    else
      -- Number, boolean, or null literal (copied verbatim)
      local j = i
      while j <= n do
        local c = str:byte(j)
        if c == 32 or c == 9 or c == 10 or c == 13 or c == 44 or c == 125 or c == 93 or c == 58 then
          break
        end
        j = j + 1
      end
      emit(str:sub(i, j - 1))
      i = j
    end
  end

  return table.concat(out)
end

--- JSON encode a Lua value with optional pretty formatting.
--- Uses Neovim's standards-compliant C JSON encoder (`vim.json.encode`) so `vim.NIL`,
--- Unicode, and control-character escapes conform to RFC 8259, then applies lossless indentation.
---@param val any
---@param pretty? boolean
---@return string
function M.json_encode(val, pretty)
  local raw = vim.json.encode(val)
  if not pretty then
    return raw
  end
  return M.format_json(raw)
end

--- Return true only for editable HTTP request source buffers (never Nuntio UI, response, or preview buffers).
---@param bufnr? integer
---@return boolean
function M.is_http_document(bufnr)
  bufnr = bufnr or vim.api.nvim_get_current_buf()
  if not bufnr or not vim.api.nvim_buf_is_valid(bufnr) then
    return false
  end
  if vim.b[bufnr].nuntio_response or vim.b[bufnr].nuntio_buffer_kind ~= nil then
    return false
  end
  local name = vim.api.nvim_buf_get_name(bufnr)
  if name:match("^nuntio://") then
    return false
  end
  local ft = vim.bo[bufnr].filetype
  return ft == "http" or ft == "rest"
end

--- Deep copy a table
---@generic T
---@param orig T
---@return T
function M.deepcopy(orig)
  return vim.deepcopy(orig)
end

return M
