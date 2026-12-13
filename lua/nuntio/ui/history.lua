local Document = require("nuntio.parser.document")
local Format = require("nuntio.ui.format")
local Grpc = require("nuntio.grpc")
local RequestId = require("nuntio.request_id")
local Session = require("nuntio.ui.session")
local Store = require("nuntio.store")
local Utils = require("nuntio.utils")

local M = {}

local diff_counter = 0

--- Format a single response entry for history selection
---@param resp NuntioStoredResponse
---@param idx integer 1-based index in Store.history
---@param is_current boolean
---@return string
function M.format_item(resp, idx, is_current)
  local status_str
  if Grpc.is_grpc(resp) then
    local s_icon = Format.status_icon(resp)
    status_str = s_icon .. Format.format_status(resp, false)
  else
    local status = tonumber(resp.status) or 0
    local s_icon = Format.status_icon(status)
    status_str = s_icon .. (status > 0 and string.format("%3d", status) or "ERR")
  end
  local method = (resp.method or "GET"):upper()
  local time_str = os.date("%H:%M:%S", resp.timestamp or os.time())
  local dur_str = Format.metric_prefix("duration") .. Format.format_duration(resp.time or 0)

  local title = Format.request_title(resp)
  local endpoint = Format.format_endpoint(resp.url)
  local target_str
  if title ~= "" and not title:match("^" .. method .. "%s+") then
    target_str = string.format("%s (%s)", Format.truncate_display(title, 26), Format.truncate_display(endpoint, 32, "middle"))
  else
    target_str = Format.truncate_display(endpoint ~= "" and endpoint or Format.sanitize_url(resp.url), 50, "middle")
  end

  local marker = is_current and (Format.icons_enabled() and " ●" or " *") or "  "
  local assert_str = ""
  if resp.assertions and resp.assertions.total > 0 then
    local sym = resp.assertions.failed == 0 and Format.symbol("ok") or Format.symbol("fail")
    assert_str = string.format("  %s %d/%d", sym, resp.assertions.passed, resp.assertions.total)
  end

  return string.format("%s #%d  %s  %-6s  %-48s  %6s  %s%s",
    marker,
    idx,
    status_str,
    method,
    target_str,
    dur_str,
    time_str,
    assert_str
  )
end

--- Resolve a request ref for request-scoped history filtering.
---@return NuntioRequestRef|nil
local function resolve_scope_request_ref()
  local bufnr = vim.api.nvim_get_current_buf()
  if Utils.is_http_document(bufnr) then
    local lines = vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
    local blocks = Document.parse_document(lines)
    local runnable = {}
    for _, b in ipairs(blocks) do
      if not b.is_shared then
        table.insert(runnable, b)
      end
    end
    local lnum = vim.api.nvim_win_get_cursor(0)[1]
    local target = Document.get_block_at_line(runnable, lnum)
    if target then
      return RequestId.from_block(target, bufnr, runnable)
    end
  end

  local selected = Session.get_selected()
  if selected and selected.request_ref then
    return selected.request_ref
  end
  return nil
end

--- Open interactive history picker.
--- Supports:
---   - `M.open()` / `M.open("all")`: all responses, newest first
---   - `M.open("request")`: responses for the current request only
---   - `M.open(on_select_fn)`: legacy callback signature
---   - `M.open({ scope?, candidates?, prompt?, on_select? })`
---@param opts? string|fun(selected: NuntioStoredResponse, idx: integer)|table
function M.open(opts)
  local on_select = nil
  local scope = "all"
  local candidates = nil
  local prompt = nil

  if type(opts) == "function" then
    on_select = opts
  elseif type(opts) == "string" then
    scope = opts
  elseif type(opts) == "table" then
    on_select = opts.on_select
    scope = opts.scope or "all"
    candidates = opts.candidates
    prompt = opts.prompt
  end

  local count = #Store.history
  if count == 0 and (not candidates or #candidates == 0) then
    vim.notify("Nuntio: response history is empty.", vim.log.levels.INFO)
    return
  end

  local selected_resp = Session.get_selected()
  local selected_id = selected_resp and selected_resp.id or nil

  local entries = {}
  if candidates then
    for _, resp in ipairs(candidates) do
      local idx = Store.index_of(resp) or 0
      table.insert(entries, { resp = resp, idx = idx })
    end
  elseif scope == "request" then
    local req_ref = resolve_scope_request_ref()
    if not req_ref then
      vim.notify("Nuntio: no request context for request-scoped history.", vim.log.levels.WARN)
      return
    end
    local filtered = Store.get_history_for_request(req_ref)
    if #filtered == 0 then
      vim.notify("Nuntio: this request has not been executed.", vim.log.levels.INFO)
      return
    end
    for _, resp in ipairs(filtered) do
      local idx = Store.index_of(resp) or 0
      table.insert(entries, { resp = resp, idx = idx })
    end
    prompt = prompt or ("Nuntio History (" .. (req_ref.display_name or req_ref.method) .. "):")
  else
    -- Reverse chronological order (newest first)
    for i = count, 1, -1 do
      table.insert(entries, { resp = Store.history[i], idx = i })
    end
  end

  if #entries == 0 then
    vim.notify("Nuntio: response history is empty.", vim.log.levels.INFO)
    return
  end

  local items = {}
  for _, entry in ipairs(entries) do
    local is_curr = (selected_id ~= nil and entry.resp.id == selected_id)
    table.insert(items, {
      label = M.format_item(entry.resp, entry.idx, is_curr),
      resp = entry.resp,
      idx = entry.idx,
    })
  end

  vim.ui.select(items, {
    prompt = prompt or "Nuntio Response History:",
    format_item = function(item) return item.label end,
  }, function(choice)
    if not choice then return end
    if on_select then
      on_select(choice.resp, choice.idx)
    else
      local View = require("nuntio.ui.view")
      View.select_response(choice.resp, { open = true })
    end
  end)
end

--- Pretty-format body text for readable diffs when JSON
---@param resp NuntioStoredResponse
---@return string[]
local function diff_lines_for(resp)
  local body = resp.body or ""
  if body ~= "" then
    body = Utils.format_json(body)
  end
  return Utils.split_lines(body)
end

--- Diff the currently selected response against the previous response in history
function M.diff_previous()
  if #Store.history == 0 then
    vim.notify("Nuntio: response history is empty.", vim.log.levels.INFO)
    return
  end

  local curr, current_idx = Session.get_selected()
  if not curr or not current_idx then
    current_idx = #Store.history
    curr = Store.history[current_idx]
  end

  if current_idx <= 1 or #Store.history < 2 then
    vim.notify("Nuntio: need at least 2 responses in history to diff.", vim.log.levels.WARN)
    return
  end

  local prev = Store.history[current_idx - 1]
  if not curr or not prev then return end

  diff_counter = diff_counter + 1

  local buf_prev = vim.api.nvim_create_buf(false, true)
  local buf_curr = vim.api.nvim_create_buf(false, true)

  for _, b in ipairs({ buf_prev, buf_curr }) do
    vim.api.nvim_set_option_value("buftype", "nofile", { buf = b })
    vim.api.nvim_set_option_value("bufhidden", "wipe", { buf = b })
    vim.api.nvim_set_option_value("swapfile", false, { buf = b })
  end

  vim.api.nvim_buf_set_lines(buf_prev, 0, -1, false, diff_lines_for(prev))
  vim.api.nvim_buf_set_lines(buf_curr, 0, -1, false, diff_lines_for(curr))
  vim.api.nvim_set_option_value("modifiable", false, { buf = buf_prev })
  vim.api.nvim_set_option_value("modifiable", false, { buf = buf_curr })

  local name_prev = Format.truncate_display(Format.request_title(prev), 36)
  local name_curr = Format.truncate_display(Format.request_title(curr), 36)

  pcall(vim.api.nvim_buf_set_name, buf_prev, string.format("nuntio://diff/%d/[#%d] %s", diff_counter, current_idx - 1, name_prev))
  pcall(vim.api.nvim_buf_set_name, buf_curr, string.format("nuntio://diff/%d/[#%d] %s", diff_counter, current_idx, name_curr))

  -- Open split diff in a dedicated tabpage
  vim.cmd("tabnew")
  local win_prev = vim.api.nvim_get_current_win()
  vim.api.nvim_win_set_buf(win_prev, buf_prev)
  vim.cmd("diffthis")

  vim.cmd("vsplit")
  local win_curr = vim.api.nvim_get_current_win()
  vim.api.nvim_win_set_buf(win_curr, buf_curr)
  vim.cmd("diffthis")

  local function close_diff()
    pcall(vim.cmd, "tabclose")
  end

  for _, b in ipairs({ buf_prev, buf_curr }) do
    vim.keymap.set("n", "q", close_diff, { buffer = b, silent = true, desc = "Nuntio: Close diff" })
  end

  vim.notify(string.format("Nuntio diff: comparing #%d vs #%d", current_idx - 1, current_idx), vim.log.levels.INFO)
end

return M
