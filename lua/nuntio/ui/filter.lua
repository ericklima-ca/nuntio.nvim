local Format = require("nuntio.ui.format")
local JSONPath = require("nuntio.parser.jsonpath")
local Session = require("nuntio.ui.session")
local Utils = require("nuntio.utils")

local M = {}

--- Stored original un-filtered body for active prompt session
---@type string|nil
M.original_body = nil

--- Target response being filtered in the active prompt
---@type NuntioStoredResponse|nil
M.target_response = nil

--- Filter prompt window and buffer
---@type integer|nil
M.filter_winid = nil
---@type integer|nil
M.filter_bufnr = nil

--- Namespace for filter prompt virtual text
local ns_id = vim.api.nvim_create_namespace("nuntio_filter_prompt")

--- Evaluate a JQ or JSONPath query against a raw body string
---@param data_str string Raw response body (typically JSON)
---@param query string Filter expression (e.g. "$.items[0]", ".slideshow.title", ".[] | .id")
---@return boolean ok Whether evaluation succeeded with results
---@return string result Formatted output string or error message
function M.eval(data_str, query)
  if not query or query == "" then
    return true, data_str
  end
  query = vim.trim(query)

  -- 1. Try JQ if available and query uses jq syntax (.prop, pipe |, array iterator [])
  local is_jq_syntax = query:find("|") ~= nil
    or query:find("%[%]") ~= nil
    or query:find("{") ~= nil
    or (query:sub(1, 1) == "." and not query:sub(1, 2):match("^%$.") and not query:match("^%.%w+$"))

  if is_jq_syntax and vim.fn.executable("jq") == 1 then
    local res = vim.fn.system({ "jq", query }, data_str)
    if vim.v.shell_error == 0 and res ~= "" then
      return true, res
    end
  end

  -- 2. Try native pure-Lua JSONPath engine
  local jp_query = query
  if jp_query:sub(1, 1) == "." and not jp_query:sub(1, 2):match("^%$.") then
    jp_query = "$" .. jp_query
  end

  local val = JSONPath.extract(data_str, jp_query)
  if val ~= nil then
    if val == vim.NIL then
      return true, "null"
    elseif type(val) == "table" then
      return true, Utils.json_encode(val, true)
    else
      return true, tostring(val)
    end
  end

  -- 3. If native JSONPath had no match, fallback to CLI jq if executable
  if vim.fn.executable("jq") == 1 then
    local jq_query = query
    if jq_query:sub(1, 2) == "$." then
      jq_query = "." .. jq_query:sub(3)
    elseif jq_query:sub(1, 1) == "$" then
      jq_query = "." .. jq_query:sub(2)
    end
    local res = vim.fn.system({ "jq", jq_query }, data_str)
    if vim.v.shell_error == 0 and res ~= "" and vim.trim(res) ~= "null" then
      return true, res
    end
  end

  return false, "No matches for query: " .. query
end

--- Get the active filter expression for the given (or currently selected) response
---@param resp? NuntioStoredResponse
---@return string|nil
function M.get_active(resp)
  return Session.get_filter(resp)
end

--- Close filter prompt window
local function close_prompt()
  if M.filter_winid and vim.api.nvim_win_is_valid(M.filter_winid) then
    pcall(vim.api.nvim_win_close, M.filter_winid, true)
    M.filter_winid = nil
  end
  if M.filter_bufnr and vim.api.nvim_buf_is_valid(M.filter_bufnr) then
    pcall(vim.api.nvim_buf_delete, M.filter_bufnr, { force = true })
    M.filter_bufnr = nil
  end
  vim.cmd("stopinsert")
  if Session.is_window_open(true) then
    pcall(vim.api.nvim_set_current_win, Session.state.winid)
  end
end

--- Preview filter expression in the response view buffer without losing response state
---@param text string
---@param is_filtered boolean
local function preview_response_buffer(text, is_filtered)
  local View = require("nuntio.ui.view")
  local buf = Session.state.bufnr
  if not buf or not vim.api.nvim_buf_is_valid(buf) then
    return
  end

  vim.api.nvim_set_option_value("modifiable", true, { buf = buf })
  local lines = Utils.split_lines(text)
  if #lines == 0 then lines = { "" } end
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, lines)

  local trimmed = vim.trim(text)
  if (trimmed:sub(1, 1) == "{" and trimmed:sub(-1) == "}")
    or (trimmed:sub(1, 1) == "[" and trimmed:sub(-1) == "]")
    or is_filtered
  then
    vim.api.nvim_set_option_value("filetype", "json", { buf = buf })
  end

  vim.api.nvim_set_option_value("modifiable", false, { buf = buf })
  View.refresh_chrome()
end

--- Open interactive Live Filter prompt for the currently selected response
function M.open()
  local View = require("nuntio.ui.view")
  local resp = Session.get_selected()
  if not resp then
    vim.notify("Nuntio: no responses available.", vim.log.levels.INFO)
    return
  end

  if not resp.body or resp.body == "" then
    vim.notify("Nuntio: selected response has an empty body.", vim.log.levels.WARN)
    return
  end

  -- Ensure response window is open and showing body view
  if not Session.is_showing_response(true) then
    View.open({ focus = false })
  end
  if Session.get_active_view() ~= "body" then
    View.switch_view("body")
  end

  local target_win = Session.state.winid
  if not target_win or not vim.api.nvim_win_is_valid(target_win) then
    vim.notify("Nuntio: no response window open to filter.", vim.log.levels.WARN)
    return
  end

  M.target_response = resp
  M.original_body = resp.body

  local win_w = vim.api.nvim_win_get_width(target_win)
  local win_h = vim.api.nvim_win_get_height(target_win)

  local width = math.max(24, math.min(win_w - 4, math.max(30, win_w - 6)))
  local row = math.max(0, win_h - 4)
  local col = math.max(0, math.floor((win_w - width) / 2))

  M.filter_bufnr = vim.api.nvim_create_buf(false, true)
  vim.api.nvim_set_option_value("buftype", "nofile", { buf = M.filter_bufnr })
  vim.api.nvim_set_option_value("bufhidden", "wipe", { buf = M.filter_bufnr })
  vim.api.nvim_set_option_value("swapfile", false, { buf = M.filter_bufnr })

  local existing = Session.get_filter(resp) or ""
  vim.api.nvim_buf_set_lines(M.filter_bufnr, 0, -1, false, { existing })

  local sep = Format.symbol("sep")
  local footer_text = table.concat({ "<CR> Apply", "<Esc> Cancel", "<C-y> Copy Path", "<C-r> Reset" }, sep)
  if vim.fn.strdisplaywidth(footer_text) + 4 > width then
    footer_text = "<CR> Apply" .. sep .. "<Esc> Cancel"
  end

  M.filter_winid = vim.api.nvim_open_win(M.filter_bufnr, true, {
    relative = "win",
    win = target_win,
    row = row,
    col = col,
    width = width,
    height = 1,
    border = "rounded",
    title = " Filter (JQ / JSONPath) ",
    title_pos = "left",
    footer = " " .. footer_text .. " ",
    footer_pos = "right",
  })

  vim.api.nvim_set_option_value("wrap", false, { win = M.filter_winid })
  vim.api.nvim_set_option_value("number", false, { win = M.filter_winid })
  vim.api.nvim_set_option_value("relativenumber", false, { win = M.filter_winid })

  local prompt_prefix = Format.icons_enabled() and "> " or "> "
  local function set_prompt_marks(status_text, status_hl)
    if not M.filter_bufnr or not vim.api.nvim_buf_is_valid(M.filter_bufnr) then return end
    vim.api.nvim_buf_clear_namespace(M.filter_bufnr, ns_id, 0, -1)
    pcall(vim.api.nvim_buf_set_extmark, M.filter_bufnr, ns_id, 0, 0, {
      virt_text = { { prompt_prefix, "NuntioWinbarFilter" } },
      virt_text_pos = "inline",
    })
    if status_text then
      pcall(vim.api.nvim_buf_set_extmark, M.filter_bufnr, ns_id, 0, 0, {
        virt_text = { { " " .. status_text, status_hl or "Comment" } },
        virt_text_pos = "eol",
      })
    end
  end

  set_prompt_marks(nil)

  -- Debounced live filtering
  local timer = nil
  local function stop_timer()
    if timer then
      pcall(function()
        timer:stop()
        timer:close()
      end)
      timer = nil
    end
  end

  local function on_change()
    stop_timer()
    timer = vim.uv.new_timer()
    timer:start(30, 0, vim.schedule_wrap(function()
      if not M.filter_bufnr or not vim.api.nvim_buf_is_valid(M.filter_bufnr) then
        return
      end

      local query = vim.api.nvim_buf_get_lines(M.filter_bufnr, 0, 1, false)[1] or ""
      if query == "" then
        set_prompt_marks(nil)
        View.refresh(true)
        return
      end

      local ok, res = M.eval(M.original_body, query)
      if ok then
        preview_response_buffer(res, true)
        set_prompt_marks(Format.symbol("ok") .. " match", "NuntioAssertPass")
      else
        set_prompt_marks("(no match)", "Comment")
      end
    end))
  end

  local group = vim.api.nvim_create_augroup("nuntio_live_filter", { clear = true })
  vim.api.nvim_create_autocmd({ "TextChangedI", "TextChanged" }, {
    group = group,
    buffer = M.filter_bufnr,
    callback = on_change,
  })
  vim.api.nvim_create_autocmd("BufWipeout", {
    group = group,
    buffer = M.filter_bufnr,
    callback = stop_timer,
  })

  local function map(keys, fn)
    for _, k in ipairs(type(keys) == "table" and keys or { keys }) do
      vim.keymap.set({ "n", "i" }, k, fn, { buffer = M.filter_bufnr, silent = true, nowait = true })
    end
  end

  map("<CR>", function()
    stop_timer()
    local query = vim.trim(vim.api.nvim_buf_get_lines(M.filter_bufnr, 0, 1, false)[1] or "")
    local target = M.target_response
    close_prompt()

    if query == "" then
      M.clear(target)
    else
      local ok, _ = M.eval(M.original_body, query)
      if ok then
        Session.set_filter(query, target)
        View.refresh(true)
        vim.notify(string.format("Nuntio: applied filter: %s", query), vim.log.levels.INFO)
      else
        vim.notify(string.format("Nuntio: no matches for: %s", query), vim.log.levels.WARN)
        Session.clear_filter(target)
        View.refresh(true)
      end
    end
  end)

  map({ "<Esc>", "<C-c>" }, function()
    stop_timer()
    close_prompt()
    View.refresh(true)
  end)

  map("<C-y>", function()
    local query = vim.trim(vim.api.nvim_buf_get_lines(M.filter_bufnr, 0, 1, false)[1] or "")
    if query ~= "" then
      vim.fn.setreg("+", query)
      vim.notify(string.format("Nuntio: copied %q to clipboard.", query), vim.log.levels.INFO)
    end
  end)

  map("<C-r>", function()
    vim.api.nvim_buf_set_lines(M.filter_bufnr, 0, -1, false, { "" })
    Session.clear_filter(M.target_response)
    View.refresh(true)
    on_change()
  end)

  vim.cmd("startinsert!")
end

--- Clear active filter for the given (or currently selected) response and restore formatted view
---@param resp? NuntioStoredResponse
function M.clear(resp)
  local target = resp or Session.get_selected()
  if not target then
    vim.notify("Nuntio: no responses available.", vim.log.levels.INFO)
    return
  end
  local had_filter = Session.get_filter(target) ~= nil
  Session.clear_filter(target)
  local View = require("nuntio.ui.view")
  if Session.state.bufnr and vim.api.nvim_buf_is_valid(Session.state.bufnr) then
    View.refresh(true)
  end
  if had_filter then
    vim.notify("nuntio: filter cleared", vim.log.levels.INFO)
  else
    vim.notify("Nuntio: no active filter to clear.", vim.log.levels.INFO)
  end
end

-- Metatable bridge: reading/writing `Filter.active_filter` stays scoped to the
-- currently selected response in Session (preserving backward compatibility while
-- fixing global filter leakage across responses).
return setmetatable(M, {
  __index = function(_, key)
    if key == "active_filter" then
      return Session.get_filter()
    end
    return nil
  end,
  __newindex = function(tbl, key, val)
    if key == "active_filter" then
      Session.set_filter(val)
    else
      rawset(tbl, key, val)
    end
  end,
})
