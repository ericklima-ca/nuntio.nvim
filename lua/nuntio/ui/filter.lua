local Format = require("nuntio.ui.format")
local JSONPath = require("nuntio.parser.jsonpath")
local JsonCompletion = require("nuntio.parser.json_completion")
local FilterExpression = require("nuntio.parser.filter_expression")
local JqTokenizer = require("nuntio.parser.jq.tokenizer")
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
M.original_json = nil
M.completion_tree = nil
M.live_timer = nil
M.live_job = nil
M.eval_generation = 0

--- Namespace for filter prompt virtual text
local ns_id = vim.api.nvim_create_namespace("nuntio_filter_prompt")

--- Evaluate a JQ or JSONPath query against a raw body string
---@param data_str string Raw response body (typically JSON)
---@param query string Filter expression (e.g. "$.items[0]", ".slideshow.title", ".[] | .id")
---@return boolean ok Whether evaluation succeeded with results
---@return string result Formatted output string or error message
function M.eval(data_str, query)
  if not query or query == "" then
    return true, data_str, "empty"
  end
  query = vim.trim(query)
  if query == "" then return true, data_str, "empty" end
  local dialect = FilterExpression.classify(query)
  if dialect == "jq" then
    if vim.fn.executable("jq") ~= 1 then
      return false, "jq is unavailable", "unavailable"
    end
    local res = vim.fn.system({ "jq", query }, data_str)
    if vim.v.shell_error ~= 0 then return false, vim.trim(res), "invalid" end
    if vim.trim(res) == "" then return true, "[]", "no_matches" end
    return true, res, "matched"
  end
  if dialect ~= "jsonpath" then
    return false, "Invalid expression: " .. query, "invalid"
  end

  local jp_query = query == "." and "$" or (query:sub(1, 1) == "." and "$" .. query or query)
  local evaluated = JSONPath.evaluate(data_str, jp_query)
  if evaluated.status == "matched" then
    local value = evaluated.value
    if value == vim.NIL then return true, "null", "matched" end
    if type(value) == "table" then return true, Utils.json_encode(value, true), "matched" end
    return true, tostring(value), "matched"
  elseif evaluated.status == "no_matches" then
    return true, "[]", "no_matches"
  elseif evaluated.status == "incomplete" then
    return false, "Incomplete expression", "incomplete"
  end
  return false, "Invalid expression: " .. query, evaluated.status
end

--- Get the active filter expression for the given (or currently selected) response
---@param resp? NuntioStoredResponse
---@return string|nil
function M.get_active(resp)
  return Session.get_filter(resp)
end

--- Close filter prompt window
local function close_prompt()
  M.eval_generation = M.eval_generation + 1
  if M.live_timer then
    pcall(function() M.live_timer:stop(); M.live_timer:close() end)
    M.live_timer = nil
  end
  if M.live_job then
    pcall(function() M.live_job:kill(15) end)
    M.live_job = nil
  end
  M.completion_tree = nil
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
  M.original_json = nil
  M.original_body = nil
  M.target_response = nil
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
  M.eval_generation = M.eval_generation + 1
  local json_ok, parsed_json = pcall(vim.json.decode, resp.body)
  M.original_json = json_ok and parsed_json or nil
  local filter_cfg = require("nuntio.config").get().filter or {}
  local completion_cfg = filter_cfg.completion or {}
  local max_completion_bytes = completion_cfg.max_response_bytes or 262144
  local completion_unavailable_message
  if completion_cfg.enabled == false then
    completion_unavailable_message = "Completion disabled"
  elseif #resp.body > max_completion_bytes then
    completion_unavailable_message = "Completion unavailable: response exceeds size limit"
  end
  M.completion_tree = completion_cfg.enabled ~= false and (#resp.body <= max_completion_bytes)
    and JsonCompletion.get_tree(resp.body, resp.id or tostring(resp)) or nil
  if not M.completion_tree and not completion_unavailable_message then
    completion_unavailable_message = "Completion unavailable: response is not valid JSON"
  end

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
  local function stop_timer()
    if M.live_timer then
      pcall(function()
        M.live_timer:stop()
        M.live_timer:close()
      end)
      M.live_timer = nil
    end
  end

  local completion_accepted = false
  local pending_completion = nil
  local function cancel_live_job()
    if M.live_job then
      pcall(function() M.live_job:kill(15) end)
      M.live_job = nil
    end
  end

  local function refresh_completion(manual)
    if completion_cfg.enabled == false then
      if manual then set_prompt_marks("Completion disabled", "Comment") end
      return
    end
    if not manual and completion_cfg.auto_trigger == false then return end
    if not M.completion_tree then
      if manual and completion_unavailable_message then
        set_prompt_marks(completion_unavailable_message, "Comment")
      end
      return
    end
    if not manual and vim.fn.mode(1):sub(1, 1) ~= "i" then return end
    local query = vim.api.nvim_buf_get_lines(M.filter_bufnr, 0, 1, false)[1] or ""
    local dialect = FilterExpression.classify(query)
    if dialect == "invalid" or dialect == "empty" then return end
    local cursor = vim.api.nvim_win_get_cursor(M.filter_winid)
    local result = JsonCompletion.complete({
      tree = M.completion_tree,
      expression = query,
      cursor_col = cursor[2],
      dialect = dialect,
      max_items = completion_cfg.max_items or 50,
      max_array_samples = completion_cfg.max_array_samples or 100,
      show_value_previews = completion_cfg.show_value_previews ~= false,
      mask_sensitive_values = completion_cfg.mask_sensitive_values ~= false,
      preview_max_length = completion_cfg.preview_max_length or 48,
    })
    if #result.candidates == 0 then
      if vim.fn.pumvisible() == 1 then
        vim.api.nvim_feedkeys(vim.api.nvim_replace_termcodes("<C-e>", true, false, true), "n", false)
      end
      return
    end

    local items = {}
    local replace_words = {}
    for _, candidate in ipairs(result.candidates) do
      local menu = completion_cfg.show_types == false and "" or candidate.detail
      if candidate.preview ~= "" then menu = menu .. "  " .. candidate.preview end
      items[#items + 1] = {
        word = candidate.insert_text,
        abbr = candidate.label,
        menu = menu,
        info = candidate.documentation or "",
        kind = candidate.kind,
      }
      replace_words[candidate.insert_text] = true
    end
    local current_line = vim.api.nvim_buf_get_lines(M.filter_bufnr, 0, 1, false)[1] or ""
    pending_completion = {
      line = current_line,
      cursor_col = cursor[2],
      replace_start = result.replace_start,
      replace_end = result.replace_end,
      words = replace_words,
    }
    local old_completeopt = vim.o.completeopt
    local options = {}
    for option in old_completeopt:gmatch("[^,]+") do
      if option ~= "menu" and option ~= "menuone" and option ~= "noselect"
        and option ~= "noinsert" and option ~= "longest" and option ~= "preinsert" then
        options[#options + 1] = option
      end
    end
    options[#options + 1] = "menuone"
    options[#options + 1] = "noselect"
    vim.o.completeopt = table.concat(options, ",")
    local ok, err = pcall(vim.fn.complete, result.replace_start + 1, items)
    vim.o.completeopt = old_completeopt
    if not ok then
      set_prompt_marks("Completion unavailable: " .. tostring(err), "Comment")
    end
  end

  local function on_change()
    stop_timer()
    cancel_live_job()
    M.eval_generation = M.eval_generation + 1
    local generation = M.eval_generation
    local timer = vim.uv.new_timer()
    M.live_timer = timer
    timer:start((filter_cfg.live_preview and filter_cfg.live_preview.debounce_ms) or 100, 0, vim.schedule_wrap(function()
      if M.live_timer == timer then M.live_timer = nil end
      pcall(function() timer:close() end)
      if not M.filter_bufnr or not vim.api.nvim_buf_is_valid(M.filter_bufnr) then
        return
      end

      local query = vim.api.nvim_buf_get_lines(M.filter_bufnr, 0, 1, false)[1] or ""
      if not completion_accepted and vim.fn.pumvisible() == 0 then refresh_completion(false) end
      completion_accepted = false
      if query == "" then
        set_prompt_marks(nil)
        preview_response_buffer(M.original_body, false)
        return
      end

      local dialect = FilterExpression.classify(query)
      if dialect == "jq" then
        if JqTokenizer.incomplete(query) then
          set_prompt_marks("Incomplete expression", "Comment")
          return
        end
        if vim.fn.executable("jq") ~= 1 then
          set_prompt_marks("jq unavailable", "Comment")
          return
        end
        if not vim.system then
          set_prompt_marks("Async jq is unavailable", "Comment")
          return
        end
        local response_id = resp.id
        set_prompt_marks("Evaluating...", "Comment")
        M.live_job = vim.system({ "jq", query }, {
          stdin = M.original_body,
          text = true,
          timeout = 2000,
        }, function(result)
          vim.schedule(function()
            if generation ~= M.eval_generation
              or not M.filter_bufnr
              or not vim.api.nvim_buf_is_valid(M.filter_bufnr)
              or not M.target_response
              or M.target_response.id ~= response_id
            then
              return
            end
            M.live_job = nil
            if result.code == 0 and result.stdout and result.stdout ~= "" then
              preview_response_buffer(result.stdout, true)
              set_prompt_marks(Format.symbol("ok") .. " match", "NuntioAssertPass")
            elseif result.code == 0 then
              preview_response_buffer("[]", true)
              set_prompt_marks("No matches", "Comment")
            else
              set_prompt_marks("Invalid expression", "Comment")
            end
          end)
        end)
        return
      end

      if dialect ~= "jsonpath" then
        set_prompt_marks("Invalid expression", "Comment")
        return
      end
      local normalized = query == "." and "$" or (query:sub(1, 1) == "." and "$" .. query or query)
      local evaluated
      if M.original_json ~= nil then
        evaluated = JSONPath.evaluate_value(M.original_json, normalized)
      else
        evaluated = JSONPath.evaluate(M.original_body, normalized)
      end
      if evaluated.status == "matched" then
        local value = evaluated.value
        local result = value == vim.NIL and "null"
          or type(value) == "table" and Utils.json_encode(value, true)
          or tostring(value)
        preview_response_buffer(result, true)
        set_prompt_marks(Format.symbol("ok") .. " match", "NuntioAssertPass")
      elseif evaluated.status == "no_matches" then
        preview_response_buffer("[]", true)
        set_prompt_marks("No matches", "Comment")
      elseif evaluated.status == "incomplete" then
        set_prompt_marks("Incomplete expression", "Comment")
      else
        set_prompt_marks("Invalid expression", "Comment")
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
    callback = function()
      stop_timer()
      cancel_live_job()
      M.eval_generation = M.eval_generation + 1
    end,
  })
  vim.api.nvim_create_autocmd("CompleteDone", {
    group = group,
    buffer = M.filter_bufnr,
    callback = function()
      completion_accepted = true
      local pending = pending_completion
      pending_completion = nil
      local item = vim.v.completed_item
      if not pending or type(item) ~= "table" or not pending.words[item.word] then return end
      if pending.replace_end <= pending.cursor_col then return end
      if not M.filter_bufnr or not vim.api.nvim_buf_is_valid(M.filter_bufnr) then return end

      local desired = pending.line:sub(1, pending.replace_start)
        .. item.word
        .. pending.line:sub(pending.replace_end + 1)
      vim.api.nvim_buf_set_lines(M.filter_bufnr, 0, 1, false, { desired })
      if M.filter_winid and vim.api.nvim_win_is_valid(M.filter_winid) then
        vim.api.nvim_win_set_cursor(M.filter_winid, { 1, pending.replace_start + #item.word })
      end
    end,
  })
  vim.api.nvim_create_autocmd("InsertCharPre", {
    group = group,
    buffer = M.filter_bufnr,
    callback = function() completion_accepted = false end,
  })

  local function map(keys, fn)
    for _, k in ipairs(type(keys) == "table" and keys or { keys }) do
      vim.keymap.set({ "n", "i" }, k, fn, { buffer = M.filter_bufnr, silent = true, nowait = true })
    end
  end

  local function feed(keys)
    vim.api.nvim_feedkeys(vim.api.nvim_replace_termcodes(keys, true, false, true), "ni", false)
  end

  local function apply_filter()
    stop_timer()
    cancel_live_job()
    local query = vim.trim(vim.api.nvim_buf_get_lines(M.filter_bufnr, 0, 1, false)[1] or "")
    local target = M.target_response
    local body = M.original_body
    local ok, _, eval_status
    if query ~= "" then ok, _, eval_status = M.eval(body, query) end
    close_prompt()

    if query == "" then
      M.clear(target)
    elseif ok or eval_status == "no_matches" then
      Session.set_filter(query, target)
      View.refresh(true)
      vim.notify(string.format("Nuntio: applied filter: %s", query), vim.log.levels.INFO)
    else
      vim.notify(string.format("Nuntio: filter is invalid: %s", query), vim.log.levels.WARN)
      View.refresh(true)
    end
  end

  map("<CR>", function()
    if vim.fn.pumvisible() == 1 then
      local selected = vim.fn.complete_info({ "selected" }).selected
      if selected and selected >= 0 then
        completion_accepted = true
        feed("<C-y>")
        return
      end
    end
    apply_filter()
  end)

  map({ "<Esc>", "<C-c>" }, function()
    if vim.fn.pumvisible() == 1 then
      feed("<C-e>")
      return
    end
    stop_timer()
    cancel_live_job()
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
    if vim.fn.pumvisible() == 1 then feed("<C-e>") end
    cancel_live_job()
    M.eval_generation = M.eval_generation + 1
    vim.api.nvim_buf_set_lines(M.filter_bufnr, 0, -1, false, { "" })
    preview_response_buffer(M.original_body, false)
    on_change()
  end)

  vim.keymap.set("i", "<Tab>", function()
    if vim.fn.pumvisible() == 1 then
      local selected = vim.fn.complete_info({ "selected" }).selected
      feed(selected and selected >= 0 and "<C-y>" or "<C-n><C-y>")
      completion_accepted = true
    else
      feed("<Tab>")
    end
  end, { buffer = M.filter_bufnr, silent = true, nowait = true })
  vim.keymap.set("i", "<S-Tab>", function()
    if vim.fn.pumvisible() == 1 then feed("<C-p>") else feed("<S-Tab>") end
  end, { buffer = M.filter_bufnr, silent = true, nowait = true })
  vim.keymap.set("i", "<C-n>", function()
    if vim.fn.pumvisible() == 1 then feed("<C-n>") else refresh_completion(true) end
  end, { buffer = M.filter_bufnr, silent = true, nowait = true })
  vim.keymap.set("i", "<C-Space>", function()
    refresh_completion(true)
  end, { buffer = M.filter_bufnr, silent = true, nowait = true })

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
