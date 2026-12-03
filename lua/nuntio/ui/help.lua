local Format = require("nuntio.ui.format")
local Highlights = require("nuntio.ui.highlights")
local Keymaps = require("nuntio.ui.keymaps")

local M = {}

---@type integer|nil
M.winid = nil
---@type integer|nil
M.bufnr = nil

local ns_id = vim.api.nvim_create_namespace("nuntio_help")

--- Format a display key string cleanly (e.g. "<Tab>" -> "Tab", "<S-Tab>" -> "Shift-Tab")
---@param key string
---@return string
local function pretty_key(key)
  if key == "<Tab>" then return "Tab" end
  if key == "<S-Tab>" then return "Shift-Tab" end
  if key == "<CR>" then return "Enter" end
  if key == "<Esc>" then return "Esc" end
  return key
end

--- Build contextual help lines and highlight spans for a given context.
---@param context "response"|"load"|"http"
---@return string[] lines
---@return table[] marks
---@return string title
function M.build_lines(context)
  local lines = {}
  local marks = {}

  local function add(text, hl)
    table.insert(lines, text)
    if hl then
      table.insert(marks, { row = #lines - 1, col = 0, end_col = #text, hl = hl })
    end
  end

  local function add_kv(key_label, desc)
    local pad = math.max(2, 20 - vim.fn.strdisplaywidth(key_label))
    local line = "  " .. key_label .. string.rep(" ", pad) .. desc
    table.insert(lines, line)
    table.insert(marks, { row = #lines - 1, col = 2, end_col = 2 + #key_label, hl = "NuntioHelpKey" })
    table.insert(marks, { row = #lines - 1, col = 2 + #key_label + pad, end_col = #line, hl = "NuntioHelpDesc" })
  end

  local title
  if context == "response" then
    title = "Nuntio — Response Help"

    local active = Keymaps.get_active_response_keymaps()
    if #active == 0 then
      add("  Default buffer keymaps are disabled (ui.keymaps.enabled = false).", "Comment")
      add("  Use :Nuntio commands below to interact with responses.", "Comment")
      add("")
    else
      local by_group = { Navigation = {}, Actions = {}, Window = {} }
      local key_by_id = {}
      for _, e in ipairs(active) do
        key_by_id[e.id] = e
      end

      -- Combine paired navigation keys neatly when both are enabled
      local paired = {}
      if key_by_id.next_view and key_by_id.prev_view then
        table.insert(by_group.Navigation, {
          key = pretty_key(key_by_id.next_view.key) .. " / " .. pretty_key(key_by_id.prev_view.key),
          desc = "Switch response view",
        })
        paired.next_view = true
        paired.prev_view = true
      end
      if key_by_id.prev_history and key_by_id.next_history then
        table.insert(by_group.Navigation, {
          key = pretty_key(key_by_id.prev_history.key) .. " / " .. pretty_key(key_by_id.next_history.key),
          desc = "Browse response history",
        })
        paired.prev_history = true
        paired.next_history = true
      end

      for _, e in ipairs(active) do
        if not paired[e.id] and by_group[e.group] then
          table.insert(by_group[e.group], {
            key = pretty_key(e.key),
            desc = e.desc,
          })
        end
      end

      for _, group_name in ipairs({ "Navigation", "Actions", "Window" }) do
        local group_items = by_group[group_name]
        if #group_items > 0 then
          add(group_name, "NuntioHelpSection")
          for _, item in ipairs(group_items) do
            add_kv(item.key, item.desc)
          end
          add("")
        end
      end
    end

    add("Commands", "NuntioHelpSection")
    add_kv(":Nuntio view [name]", "Switch view (body, headers, all, stats, raw, chain, tests)")
    add_kv(":Nuntio explore", "Open JSON Explorer actions / tree for current response")
    add_kv(":Nuntio generate_tests", "Generate # @assert tests from current response")
    add_kv(":Nuntio toggle", "Toggle response window visibility")
    add_kv(":Nuntio response", "Show latest response for request under cursor")
    add_kv(":Nuntio last", "Show latest executed response")
    add_kv(":Nuntio history", "Browse response history (or :Nuntio history request)")
  elseif context == "load" then
    title = "Nuntio — Load Test Help"

    local defs = Keymaps.load_definitions()
    local by_group = { Actions = {}, Window = {} }
    for _, d in ipairs(defs) do
      if by_group[d.group] then
        table.insert(by_group[d.group], d)
      end
    end
    for _, group_name in ipairs({ "Actions", "Window" }) do
      if #by_group[group_name] > 0 then
        add(group_name, "NuntioHelpSection")
        for _, item in ipairs(by_group[group_name]) do
          add_kv(pretty_key(item.key), item.desc)
        end
        add("")
      end
    end

    add("Commands", "NuntioHelpSection")
    add_kv(":Nuntio load [opts]", "Run load test (requests= concurrency= duration= timeout=)")
    add_kv(":Nuntio cancel", "Cancel running load test")
    add_kv(":Nuntio open", "Return to selected HTTP response")
  else
    title = "Nuntio — Commands"

    add("Execution", "NuntioHelpSection")
    add_kv(":Nuntio run", "Execute request under cursor (or visual selection)")
    add_kv(":Nuntio run_all", "Execute all requests in current document")
    add_kv(":Nuntio replay", "Execute the latest request again")
    add_kv(":Nuntio load [opts]", "Load test request or scenario under cursor")
    add("")

    add("Response Inspection (No HTTP Execution)", "NuntioHelpSection")
    add_kv(":Nuntio open", "Open the selected response")
    add_kv(":Nuntio close", "Close the response window")
    add_kv(":Nuntio toggle", "Toggle response window visibility")
    add_kv(":Nuntio focus", "Focus response window (opens if closed)")
    add_kv(":Nuntio response", "Show latest response for request under cursor")
    add_kv(":Nuntio last", "Show latest executed response")
    add_kv(":Nuntio view [name]", "Switch response view tab")
    add_kv(":Nuntio history", "Browse response history (all / request)")
    add_kv(":Nuntio diff", "Compare selected response with previous")
    add_kv(":Nuntio filter", "Filter response body with JQ / JSONPath")
    add("")

    add("Navigation & Tools", "NuntioHelpSection")
    add_kv(":Nuntio endpoints [spec]", "Browse OpenAPI endpoints and insert/run requests")
    add_kv(":Nuntio openapi [arg]", "Load, status, reload, clear, auth [url], or trust [url] OpenAPI spec")
    add_kv(":Nuntio explore", "Interactive JSON Explorer (actions & collapsible tree)")
    add_kv(":Nuntio generate_tests", "Generate smart # @assert tests from a response")
    add_kv(":Nuntio find [scope]", "Fuzzy-search requests (buffer / workspace)")
    add_kv(":Nuntio next / prev", "Jump to next / previous request")
    add_kv(":Nuntio env", "Switch active environment")
    add_kv(":Nuntio inspect", "Preview resolved request and cURL command")
    add_kv(":Nuntio curl", "Copy request as cURL")
    add_kv(":Nuntio from_curl", "Insert .http request from cURL")
    add_kv(":Nuntio format", "Format current .http document")
    add_kv(":Nuntio cookies", "Inspect or clear cookie jar")
  end

  return lines, marks, title
end

--- Detect the best help context for the current buffer
---@return "response"|"load"|"http"
function M.detect_context()
  local name = vim.api.nvim_buf_get_name(0)
  if name == "nuntio://response" then
    return "response"
  elseif name == "nuntio://load" then
    return "load"
  end
  return "http"
end

--- Close contextual help popup if open
function M.close()
  if M.winid and vim.api.nvim_win_is_valid(M.winid) then
    pcall(vim.api.nvim_win_close, M.winid, true)
  end
  M.winid = nil
  M.bufnr = nil
end

--- Open contextual help floating window (toggles off if already open)
---@param context? "response"|"load"|"http"
function M.open(context)
  if M.winid and vim.api.nvim_win_is_valid(M.winid) then
    M.close()
    return
  end

  Highlights.setup()
  context = context or M.detect_context()
  local lines, marks, title = M.build_lines(context)

  -- Calculate responsive float geometry
  local max_line_w = 0
  for _, l in ipairs(lines) do
    local w = vim.fn.strdisplaywidth(l)
    if w > max_line_w then max_line_w = w end
  end

  local max_w = math.max(24, vim.o.columns - 6)
  local max_h = math.max(8, vim.o.lines - 6)
  local width = math.min(max_w, math.max(40, max_line_w + 4))
  local height = math.min(max_h, #lines)
  local row = math.max(0, math.floor((vim.o.lines - height) / 2) - 1)
  local col = math.max(0, math.floor((vim.o.columns - width) / 2))

  local buf = vim.api.nvim_create_buf(false, true)
  vim.api.nvim_set_option_value("buftype", "nofile", { buf = buf })
  vim.api.nvim_set_option_value("bufhidden", "wipe", { buf = buf })
  vim.api.nvim_set_option_value("swapfile", false, { buf = buf })
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, lines)

  for _, m in ipairs(marks) do
    pcall(vim.api.nvim_buf_set_extmark, buf, ns_id, m.row, m.col, {
      end_col = m.end_col,
      hl_group = m.hl,
    })
  end

  vim.api.nvim_set_option_value("modifiable", false, { buf = buf })
  vim.api.nvim_set_option_value("filetype", "nuntio_help", { buf = buf })

  local sep = Format.symbol("sep")
  local win = vim.api.nvim_open_win(buf, true, {
    relative = "editor",
    width = width,
    height = height,
    row = row,
    col = col,
    style = "minimal",
    border = "rounded",
    title = " " .. Format.truncate_display(title, width - 4) .. " ",
    title_pos = "center",
    footer = " q / Esc Close" .. sep .. "? Toggle ",
    footer_pos = "right",
  })

  vim.api.nvim_set_option_value("wrap", true, { win = win })
  vim.api.nvim_set_option_value("cursorline", false, { win = win })

  M.winid = win
  M.bufnr = buf

  for _, key in ipairs({ "q", "<Esc>", "?" }) do
    vim.keymap.set("n", key, M.close, { buffer = buf, silent = true, nowait = true, desc = "Nuntio: Close help" })
  end

  local group = vim.api.nvim_create_augroup("NuntioHelpWin", { clear = true })
  vim.api.nvim_create_autocmd({ "WinClosed", "BufLeave" }, {
    group = group,
    buffer = buf,
    once = true,
    callback = function()
      M.close()
    end,
  })
end

return M
