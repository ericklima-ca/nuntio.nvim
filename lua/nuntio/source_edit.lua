local Document = require("nuntio.parser.document")
local RequestId = require("nuntio.request_id")
local Session = require("nuntio.ui.session")
local Utils = require("nuntio.utils")

local M = {}

--- Locate the originating HTTP buffer and request block for a stored response.
--- Prefers an already-loaded buffer matching `request_ref`, falling back to loading the file on disk.
---@param resp? NuntioStoredResponse
---@return integer|nil bufnr
---@return NuntioBlock|nil block
---@return string[]|nil lines
function M.locate_block_for_response(resp)
  if not resp or not resp.request_ref then
    return nil, nil, nil
  end

  local ref = resp.request_ref
  local target_buf = nil

  -- 1. Check ref.bufnr if still valid and matching the same source
  if ref.bufnr and ref.bufnr > 0 and vim.api.nvim_buf_is_valid(ref.bufnr) and vim.api.nvim_buf_is_loaded(ref.bufnr) then
    local src = RequestId.source_for_buffer(ref.bufnr)
    if RequestId.same_source({ source_key = src, bufnr = ref.bufnr }, ref) then
      target_buf = ref.bufnr
    end
  end

  -- 2. Search open loaded buffers for matching filepath
  if not target_buf and ref.filepath and ref.filepath ~= "" then
    local want = vim.fs.normalize(ref.filepath)
    for _, b in ipairs(vim.api.nvim_list_bufs()) do
      if vim.api.nvim_buf_is_valid(b) and vim.api.nvim_buf_is_loaded(b) then
        local bname = vim.api.nvim_buf_get_name(b)
        if bname ~= "" and vim.fs.normalize(vim.fn.fnamemodify(bname, ":p")) == want then
          target_buf = b
          break
        end
      end
    end
  end

  -- 3. Load from disk if file exists
  if not target_buf and ref.filepath and ref.filepath ~= "" and vim.uv.fs_stat(ref.filepath) then
    local b = vim.fn.bufadd(ref.filepath)
    if b and b > 0 then
      pcall(vim.fn.bufload, b)
      if vim.api.nvim_buf_is_valid(b) and vim.api.nvim_buf_is_loaded(b) then
        target_buf = b
      end
    end
  end

  if not target_buf then
    return nil, nil, nil
  end

  local lines = vim.api.nvim_buf_get_lines(target_buf, 0, -1, false)
  local blocks = Document.parse_document(lines)
  local runnable = {}
  for _, b in ipairs(blocks) do
    if not b.is_shared then
      table.insert(runnable, b)
    end
  end

  -- Match by exact fingerprint + occurrence index
  local matched = nil
  if ref.fingerprint and ref.fingerprint ~= "" then
    for _, b in ipairs(runnable) do
      local b_ref = RequestId.from_block(b, target_buf, runnable)
      if b_ref.fingerprint == ref.fingerprint and (b_ref.same_fp_index or 1) == (ref.same_fp_index or 1) then
        matched = b
        break
      end
    end
  end

  -- Fallback: explicit `# @name`
  if not matched and ref.explicit_name and ref.explicit_name ~= "" then
    for _, b in ipairs(runnable) do
      if b.explicit_name == ref.explicit_name then
        matched = b
        break
      end
    end
  end

  -- Fallback: unique heading match
  if not matched and ref.heading and ref.heading ~= "" then
    local heading_matches = {}
    for _, b in ipairs(runnable) do
      if b.heading == ref.heading then
        table.insert(heading_matches, b)
      end
    end
    if #heading_matches == 1 then
      matched = heading_matches[1]
    end
  end

  -- Fallback: line overlap (e.g. if user already edited headers/body)
  if not matched and ref.icon_line then
    for _, b in ipairs(runnable) do
      if ref.icon_line >= b.start_line and ref.icon_line <= b.end_line then
        matched = b
        break
      end
    end
  end

  return target_buf, matched, lines
end

--- Collect normalized existing `# @...` directive lines in a block (for deduplication).
---@param lines string[]
---@param block NuntioBlock
---@return table<string, boolean>
function M.get_block_directive_set(lines, block)
  local set = {}
  if not lines or not block then
    return set
  end
  local start_l = math.max(1, block.start_line or 1)
  local end_l = math.min(#lines, block.icon_line or block.end_line or #lines)
  for i = start_l, end_l do
    local trimmed = Utils.trim(lines[i] or "")
    if trimmed:match("^#%s*@") then
      local norm = trimmed:gsub("^#%s*@", "# @"):gsub("%s+", " ")
      set[norm] = true
    end
  end
  return set
end

--- Refresh document decorations and diagnostics after editing an HTTP source buffer.
---@param bufnr integer
local function refresh_http_buffer(bufnr)
  if not bufnr or not vim.api.nvim_buf_is_valid(bufnr) then
    return
  end
  local ok_div, Dividers = pcall(require, "nuntio.ui.dividers")
  if ok_div and Dividers.render then
    pcall(Dividers.render, bufnr)
  end
  local ok_diag, Diagnostics = pcall(require, "nuntio.lsp.diagnostics")
  if ok_diag and Diagnostics.check then
    pcall(Diagnostics.check, bufnr)
  end
end

--- Insert one or more `# @...` directive lines cleanly right above the originating request line.
--- Automatically deduplicates directives already present on the block.
---@param resp NuntioStoredResponse
---@param directive_lines string[]
---@return { ok: boolean, inserted: integer, skipped: integer, bufnr?: integer, line?: integer, reason?: string }
function M.insert_directives(resp, directive_lines)
  if not directive_lines or #directive_lines == 0 then
    return { ok = false, inserted = 0, skipped = 0, reason = "no directives provided" }
  end

  local bufnr, block, lines = M.locate_block_for_response(resp)
  if not bufnr or not block or not lines then
    return { ok = false, inserted = 0, skipped = 0, reason = "originating request buffer could not be located" }
  end

  if not vim.api.nvim_get_option_value("modifiable", { buf = bufnr }) then
    return { ok = false, inserted = 0, skipped = 0, bufnr = bufnr, reason = "originating buffer is not modifiable" }
  end

  local existing = M.get_block_directive_set(lines, block)
  local to_insert = {}
  local skipped = 0

  for _, raw in ipairs(directive_lines) do
    local trimmed = Utils.trim(raw or "")
    if trimmed ~= "" then
      local norm = trimmed:gsub("^#%s*@", "# @"):gsub("%s+", " ")
      if existing[norm] then
        skipped = skipped + 1
      else
        existing[norm] = true
        table.insert(to_insert, trimmed)
      end
    end
  end

  if #to_insert == 0 then
    return { ok = true, inserted = 0, skipped = skipped, bufnr = bufnr, line = block.icon_line }
  end

  -- Insert right above the HTTP method/URL line (`block.icon_line`, 1-based -> 0-based row `icon_line - 1`)
  local insert_row = math.max(0, (block.icon_line or block.start_line or 1) - 1)
  vim.api.nvim_buf_set_lines(bufnr, insert_row, insert_row, false, to_insert)
  refresh_http_buffer(bufnr)

  return {
    ok = true,
    inserted = #to_insert,
    skipped = skipped,
    bufnr = bufnr,
    line = insert_row + 1,
  }
end

--- Convert a request title/endpoint into a clean `# @name` identifier slug.
---@param raw? string
---@return string
function M.slugify_name(raw)
  local s = (raw or "request"):lower()
  s = s:gsub("^https?://[^/]+", "")
  s = s:gsub("%?.*$", "")
  s = s:gsub("[^%w]+", "_")
  s = s:gsub("^_+", ""):gsub("_+$", "")
  if s == "" or s:match("^%d") then
    s = "req_" .. s
  end
  return s:sub(1, 32)
end

--- Ensure the originating request for `resp` has an explicit `# @name` (inserting one if missing).
---@param resp NuntioStoredResponse
---@param preferred_name? string
---@return string name, boolean added
function M.ensure_request_name(resp, preferred_name)
  local bufnr, block = M.locate_block_for_response(resp)
  if block and block.explicit_name and block.explicit_name ~= "" then
    return block.explicit_name, false
  end

  local name = preferred_name
  if not name or name == "" then
    local seed = (resp.request_ref and (resp.request_ref.explicit_name or resp.request_ref.heading))
      or resp.name
      or resp.url
      or "request"
    name = M.slugify_name(seed)
  end

  if bufnr and block and vim.api.nvim_get_option_value("modifiable", { buf = bufnr }) then
    local res = M.insert_directives(resp, { "# @name " .. name })
    if res.ok and res.inserted > 0 then
      return name, true
    end
  end

  return name, false
end

--- Find the best target HTTP buffer (current buffer, originating editor window buffer, or new scratchpad).
---@param preferred_bufnr? integer
---@return integer bufnr, integer|nil winid
function M.resolve_target_http_buffer(preferred_bufnr)
  if preferred_bufnr and vim.api.nvim_buf_is_valid(preferred_bufnr) and Utils.is_http_document(preferred_bufnr) then
    local w = vim.fn.bufwinid(preferred_bufnr)
    return preferred_bufnr, (w ~= -1 and w or nil)
  end

  local cur = vim.api.nvim_get_current_buf()
  if Utils.is_http_document(cur) then
    return cur, vim.api.nvim_get_current_win()
  end

  local origin = Session.state.origin_winid
  if origin and vim.api.nvim_win_is_valid(origin) then
    local obuf = vim.api.nvim_win_get_buf(origin)
    if Utils.is_http_document(obuf) then
      return obuf, origin
    end
  end

  -- Check any visible window with an HTTP document
  for _, win in ipairs(vim.api.nvim_tabpage_list_wins(0)) do
    local b = vim.api.nvim_win_get_buf(win)
    if Utils.is_http_document(b) then
      return b, win
    end
  end

  -- Create a fresh editable HTTP buffer in current window
  local buf = vim.api.nvim_create_buf(true, false)
  vim.api.nvim_set_option_value("filetype", "http", { buf = buf })
  vim.api.nvim_set_current_buf(buf)
  return buf, vim.api.nvim_get_current_win()
end

--- Insert a generated `.http` request block cleanly into an HTTP buffer and move cursor to it.
---@param request_lines string[]
---@param preferred_bufnr? integer
---@return integer bufnr, integer start_line 1-based start line of inserted block
function M.insert_request_block(request_lines, preferred_bufnr)
  local bufnr, winid = M.resolve_target_http_buffer(preferred_bufnr)
  local existing = vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
  local is_empty = (#existing == 0) or (#existing == 1 and Utils.trim(existing[1]) == "")

  local payload = {}
  local insert_row
  if is_empty then
    for _, l in ipairs(request_lines) do
      table.insert(payload, l)
    end
    vim.api.nvim_buf_set_lines(bufnr, 0, -1, false, payload)
    insert_row = 1
  else
    -- Append cleanly at end of buffer with a single blank line separator
    local last_non_empty = #existing
    while last_non_empty > 0 and Utils.trim(existing[last_non_empty]) == "" do
      last_non_empty = last_non_empty - 1
    end
    if last_non_empty > 0 then
      table.insert(payload, "")
    end
    for _, l in ipairs(request_lines) do
      table.insert(payload, l)
    end
    vim.api.nvim_buf_set_lines(bufnr, last_non_empty, #existing, false, payload)
    insert_row = last_non_empty + (last_non_empty > 0 and 2 or 1)
  end

  refresh_http_buffer(bufnr)
  if winid and vim.api.nvim_win_is_valid(winid) then
    pcall(vim.api.nvim_set_current_win, winid)
    pcall(vim.api.nvim_win_set_cursor, winid, { insert_row, 0 })
  end

  return bufnr, insert_row
end

return M
