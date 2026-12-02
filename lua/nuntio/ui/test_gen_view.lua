local Assertions = require("nuntio.assertions")
local Document = require("nuntio.parser.document")
local Format = require("nuntio.ui.format")
local Highlights = require("nuntio.ui.highlights")
local RequestId = require("nuntio.request_id")
local Session = require("nuntio.ui.session")
local SourceEdit = require("nuntio.source_edit")
local Store = require("nuntio.store")
local TestGen = require("nuntio.test_gen")
local Utils = require("nuntio.utils")

local M = {}

local ns_id = vim.api.nvim_create_namespace("nuntio_test_gen")

---@type integer|nil
M.winid = nil
---@type integer|nil
M.bufnr = nil

--- Close the assertion generator floating selector if open
function M.close()
  if M.winid and vim.api.nvim_win_is_valid(M.winid) then
    pcall(vim.api.nvim_win_close, M.winid, true)
  end
  M.winid = nil
  M.bufnr = nil
end

--- Resolve the target response for `:Nuntio generate_tests`:
--- If cursor is in an HTTP document, prefers the stored response matching the request under cursor;
--- otherwise falls back to the currently selected response in Session.
---@return NuntioStoredResponse|nil
local function resolve_target_response()
  local cur_buf = vim.api.nvim_get_current_buf()
  if Utils.is_http_document(cur_buf) then
    local lines = vim.api.nvim_buf_get_lines(cur_buf, 0, -1, false)
    local blocks = Document.parse_document(lines)
    local runnable = {}
    for _, b in ipairs(blocks) do
      if not b.is_shared then
        table.insert(runnable, b)
      end
    end
    local lnum = vim.api.nvim_win_get_cursor(0)[1]
    local block = Document.get_block_at_line(runnable, lnum)
    if block then
      local ref = RequestId.from_block(block, cur_buf, runnable)
      local matched = Store.find_response_for_request(ref, runnable)
      if matched then
        return matched
      end
    end
  end
  return Session.get_selected() or Store.get_last_response()
end

--- Open the interactive `# @assert` generator checklist for a response.
---@param resp? NuntioStoredResponse
function M.open(resp)
  M.close()

  resp = resp or resolve_target_response()
  if not resp then
    vim.notify("Nuntio: execute a request first before generating assertions.", vim.log.levels.INFO)
    return
  end

  local suggestions = TestGen.generate(resp)
  if #suggestions == 0 then
    vim.notify("Nuntio: no assertions could be suggested for this response.", vim.log.levels.INFO)
    return
  end

  -- Snapshot default selections for `d` reset
  local defaults = {}
  for i, s in ipairs(suggestions) do
    defaults[i] = s.selected
  end

  Highlights.setup()
  local sep = Format.symbol("sep")
  local req_title = Format.request_title(resp)

  local buf = vim.api.nvim_create_buf(false, true)
  vim.b[buf].nuntio_buffer_kind = "test_gen"
  vim.api.nvim_set_option_value("buftype", "nofile", { buf = buf })
  vim.api.nvim_set_option_value("bufhidden", "wipe", { buf = buf })
  vim.api.nvim_set_option_value("swapfile", false, { buf = buf })
  vim.api.nvim_set_option_value("filetype", "nuntio_test_gen", { buf = buf })

  local max_dir_w = 34
  for _, s in ipairs(suggestions) do
    local w = vim.fn.strdisplaywidth(s.directive)
    if w > max_dir_w then max_dir_w = w end
  end
  max_dir_w = math.min(max_dir_w, 58)

  local width = math.min(math.max(66, max_dir_w + 34), math.max(40, vim.o.columns - 6))
  local height = math.min(#suggestions + 4, math.max(10, vim.o.lines - 6))

  local win = vim.api.nvim_open_win(buf, true, {
    relative = "editor",
    width = width,
    height = height,
    row = math.max(0, math.floor((vim.o.lines - height) / 2) - 1),
    col = math.max(0, math.floor((vim.o.columns - width) / 2)),
    style = "minimal",
    border = "rounded",
    title = " Generate Assertions" .. sep .. Format.truncate_display(req_title, 30) .. " ",
    title_pos = "center",
    footer = " Space Toggle" .. sep .. "Enter Insert" .. sep .. "e Edit" .. sep .. "a All" .. sep .. "n None" .. sep .. "y Copy" .. sep .. "q Close ",
    footer_pos = "center",
  })
  vim.api.nvim_set_option_value("cursorline", true, { scope = "local", win = win })
  vim.api.nvim_set_option_value("wrap", false, { scope = "local", win = win })

  M.winid = win
  M.bufnr = buf

  local item_start_line = 3 -- 1-based line where suggestion[1] appears

  local function count_selected()
    local c = 0
    for _, s in ipairs(suggestions) do
      if s.selected then c = c + 1 end
    end
    return c
  end

  local function render()
    if not vim.api.nvim_buf_is_valid(buf) then return end
    local lines = {}
    local marks = {}

    local sel_count = count_selected()
    local header = string.format(" %s %s  (%d/%d selected)",
      (resp.method or "GET"):upper(),
      Format.truncate_display(Format.format_endpoint(resp.url), math.max(12, width - 26), "middle"),
      sel_count,
      #suggestions
    )
    table.insert(lines, header)
    table.insert(marks, { row = 0, col = 1, end_col = #header, hl = "NuntioResponseTitle" })
    table.insert(lines, " " .. string.rep(Format.icons_enabled() and "─" or "-", math.max(12, width - 2)))
    table.insert(marks, { row = 1, col = 1, end_col = #lines[2], hl = "NuntioResponseRule" })

    for _, s in ipairs(suggestions) do
      local box = s.selected and "[x]" or "[ ]"
      local dir_display = Format.truncate_display(s.directive, max_dir_w)
      local pad = math.max(2, max_dir_w - vim.fn.strdisplaywidth(dir_display) + 2)
      local reason_budget = math.max(8, width - 6 - max_dir_w - 4)
      local reason_display = Format.truncate_display(s.reason or "", reason_budget)
      local line = string.format(" %s %s%s%s", box, dir_display, string.rep(" ", pad), reason_display)
      local row = #lines
      table.insert(lines, line)

      local box_hl = s.selected and "NuntioCheckboxChecked" or "NuntioCheckboxUnchecked"
      local dir_hl = s.already_exists and "Comment" or (s.selected and "NuntioHelpDesc" or "Comment")
      table.insert(marks, { row = row, col = 1, end_col = 4, hl = box_hl })
      table.insert(marks, { row = row, col = 5, end_col = 5 + #dir_display, hl = dir_hl })
      table.insert(marks, { row = row, col = 5 + #dir_display + pad, end_col = #line, hl = "Comment" })
    end

    vim.api.nvim_set_option_value("modifiable", true, { buf = buf })
    vim.api.nvim_buf_set_lines(buf, 0, -1, false, lines)
    vim.api.nvim_buf_clear_namespace(buf, ns_id, 0, -1)
    for _, m in ipairs(marks) do
      pcall(vim.api.nvim_buf_set_extmark, buf, ns_id, m.row, m.col, {
        end_col = m.end_col,
        hl_group = m.hl,
      })
    end
    vim.api.nvim_set_option_value("modifiable", false, { buf = buf })
  end

  local function current_idx()
    if not vim.api.nvim_win_is_valid(win) then return nil end
    local lnum = vim.api.nvim_win_get_cursor(win)[1]
    local idx = lnum - (item_start_line - 1)
    if idx >= 1 and idx <= #suggestions then
      return idx
    end
    return nil
  end

  local function selected_directives()
    local out = {}
    for _, s in ipairs(suggestions) do
      if s.selected then
        table.insert(out, s.directive)
      end
    end
    return out
  end

  render()
  pcall(vim.api.nvim_win_set_cursor, win, { item_start_line, 1 })

  local function map(lhs, fn, desc)
    vim.keymap.set("n", lhs, fn, { buffer = buf, nowait = true, silent = true, desc = "Nuntio: " .. desc })
  end

  local function toggle_cur()
    local idx = current_idx()
    if not idx then return end
    suggestions[idx].selected = not suggestions[idx].selected
    render()
  end

  map("<Space>", toggle_cur, "Toggle assertion")
  map("x", toggle_cur, "Toggle assertion")
  map("a", function()
    for _, s in ipairs(suggestions) do
      if not s.already_exists then
        s.selected = true
      end
    end
    render()
  end, "Select all assertions")
  map("n", function()
    for _, s in ipairs(suggestions) do
      s.selected = false
    end
    render()
  end, "Deselect all assertions")
  map("d", function()
    for i, s in ipairs(suggestions) do
      s.selected = defaults[i]
    end
    render()
  end, "Reset to recommended defaults")
  map("e", function()
    local idx = current_idx()
    if not idx then return end
    local item = suggestions[idx]
    vim.ui.input({
      prompt = "Edit # @assert expression: ",
      default = item.expr,
    }, function(input)
      if not input then return end
      local expr = Utils.trim(input)
      if expr == "" then return end
      local ok, err = Assertions.parse(expr)
      if not ok then
        vim.notify("Nuntio: invalid assertion — " .. tostring(err), vim.log.levels.WARN)
        return
      end
      item.expr = expr
      item.directive = "# @assert " .. expr
      item.selected = true
      item.reason = "edited"
      render()
    end)
  end, "Edit assertion expression")

  map("<CR>", function()
    local chosen = selected_directives()
    if #chosen == 0 then
      vim.notify("Nuntio: no assertions selected.", vim.log.levels.INFO)
      return
    end
    M.close()
    local res = SourceEdit.insert_directives(resp, chosen)
    if res.ok then
      local msg = string.format("Nuntio: inserted %d assertion%s", res.inserted, res.inserted == 1 and "" or "s")
      if res.skipped > 0 then
        msg = msg .. string.format(" (%d already present)", res.skipped)
      end
      vim.notify(msg .. ".", vim.log.levels.INFO)
    else
      local text = table.concat(chosen, "\n")
      vim.fn.setreg("+", text)
      vim.fn.setreg('"', text)
      vim.notify(string.format("Nuntio: copied %d assertion(s) to clipboard (%s).", #chosen, res.reason or "no source buffer"), vim.log.levels.INFO)
    end
  end, "Insert selected assertions into request")

  map("y", function()
    local chosen = selected_directives()
    if #chosen == 0 then
      vim.notify("Nuntio: no assertions selected.", vim.log.levels.INFO)
      return
    end
    local text = table.concat(chosen, "\n")
    vim.fn.setreg("+", text)
    vim.fn.setreg('"', text)
    M.close()
    vim.notify(string.format("Nuntio: copied %d assertion%s to clipboard.", #chosen, #chosen == 1 and "" or "s"), vim.log.levels.INFO)
  end, "Copy selected assertions to clipboard")

  map("q", M.close, "Close assertion generator")
  map("<Esc>", M.close, "Close assertion generator")

  local group = vim.api.nvim_create_augroup("NuntioTestGenWin", { clear = true })
  vim.api.nvim_create_autocmd("WinClosed", {
    group = group,
    pattern = tostring(win),
    once = true,
    callback = function()
      M.winid = nil
      M.bufnr = nil
    end,
  })
end

return M
