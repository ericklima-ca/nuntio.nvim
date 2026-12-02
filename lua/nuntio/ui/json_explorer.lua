local Format = require("nuntio.ui.format")
local Highlights = require("nuntio.ui.highlights")
local JsonCursor = require("nuntio.parser.json_cursor")
local Session = require("nuntio.ui.session")
local SourceEdit = require("nuntio.source_edit")
local Store = require("nuntio.store")
local Utils = require("nuntio.utils")

local M = {}

local menu_ns = vim.api.nvim_create_namespace("nuntio_json_menu")
local tree_ns = vim.api.nvim_create_namespace("nuntio_json_tree")

--- Cached parsed JSON tree for the currently rendered response buffer
---@type { sig: string|nil, tree: NuntioJsonNode|nil }
local tree_cache = { sig = nil, tree = nil }

---@type integer|nil
M.menu_winid = nil
---@type integer|nil
M.tree_winid = nil

--- Get (or parse & cache) the JSON AST for the current response JSON context.
---@param ctx table
---@return NuntioJsonNode|nil
local function get_cached_tree(ctx)
  if not ctx or not ctx.json_str or ctx.json_str == "" then
    return nil
  end
  local sig = ctx.cache_key or tostring(#ctx.json_str)
  if tree_cache.sig == sig and tree_cache.tree then
    return tree_cache.tree
  end
  local tree = JsonCursor.parse_tree(ctx.json_str)
  tree_cache.sig = sig
  tree_cache.tree = tree
  return tree
end

--- Clear cached JSON AST (e.g. on reset or buffer wipeout)
function M.clear_cache()
  tree_cache.sig = nil
  tree_cache.tree = nil
end

--- Resolve the JSON node under the cursor in the response buffer (works in both `Body` and `All` views).
---@return NuntioJsonNode|nil node
---@return table|nil ctx
---@return NuntioJsonNode|nil tree
function M.get_node_at_cursor()
  local View = require("nuntio.ui.view")
  local ctx = View.get_json_body_context()
  if not ctx then
    return nil, nil, nil
  end

  local tree = get_cached_tree(ctx)
  if not tree then
    return nil, ctx, nil
  end

  local win = Session.state.winid
  if not win or not vim.api.nvim_win_is_valid(win) then
    return tree, ctx, tree
  end

  local cursor = vim.api.nvim_win_get_cursor(win)
  local rel_row = (cursor[1] - 1) - (ctx.body_start_row or 0)
  local col = cursor[2]
  if rel_row < 0 then
    return nil, ctx, tree
  end

  local node = JsonCursor.node_at_pos(tree, rel_row, col)
  return node, ctx, tree
end

--- Fast O(depth) JSONPath breadcrumb for the response statusline on CursorMoved.
---@return string|nil
function M.get_cursor_breadcrumb()
  local node = M.get_node_at_cursor()
  if node and node.path then
    return node.path
  end
  return nil
end

--- Copy a string to system (+) and unnamed (") registers.
---@param text string
local function copy_to_registers(text)
  vim.fn.setreg("+", text)
  vim.fn.setreg('"', text)
end

--- Copy JSONPath at cursor directly (`gp` / `:Nuntio json_path`).
function M.copy_path_at_cursor()
  local node = M.get_node_at_cursor()
  if not node then
    vim.notify("Nuntio: move cursor onto a JSON field in Body or All view.", vim.log.levels.INFO)
    return
  end
  copy_to_registers(node.path)
  vim.notify("Nuntio: copied JSONPath `" .. node.path .. "`", vim.log.levels.INFO)
end

--- Close floating contextual action menu if open
function M.close_menu()
  if M.menu_winid and vim.api.nvim_win_is_valid(M.menu_winid) then
    pcall(vim.api.nvim_win_close, M.menu_winid, true)
  end
  M.menu_winid = nil
end

--- Close interactive JSON tree explorer if open
function M.close_tree()
  if M.tree_winid and vim.api.nvim_win_is_valid(M.tree_winid) then
    pcall(vim.api.nvim_win_close, M.tree_winid, true)
  end
  M.tree_winid = nil
end

--- Run "Create assertion" workflow for a given JSON node & response.
---@param node NuntioJsonNode
---@param resp NuntioStoredResponse
function M.action_create_assert(node, resp)
  local opts = JsonCursor.assertion_options(node)
  if #opts == 0 then
    vim.notify("Nuntio: cannot build assertion for path `" .. tostring(node.path) .. "`.", vim.log.levels.WARN)
    return
  end

  vim.ui.select(opts, {
    prompt = "Create assertion for " .. node.path .. ":",
    format_item = function(item) return item.label end,
  }, function(choice)
    if not choice then return end
    local res = SourceEdit.insert_directives(resp, { choice.directive })
    if res.ok then
      if res.inserted > 0 then
        vim.notify("Nuntio: inserted `" .. choice.directive .. "`", vim.log.levels.INFO)
      else
        vim.notify("Nuntio: assertion already exists in request.", vim.log.levels.INFO)
      end
    else
      copy_to_registers(choice.directive)
      vim.notify("Nuntio: copied `" .. choice.directive .. "` to clipboard (" .. (res.reason or "no source buffer") .. ").", vim.log.levels.INFO)
    end
  end)
end

--- Run "Extract variable (# @env-json-key)" workflow for a given JSON node & response.
---@param node NuntioJsonNode
---@param resp NuntioStoredResponse
function M.action_extract_var(node, resp)
  local default_name = JsonCursor.suggest_var_name(node)
  vim.ui.input({
    prompt = string.format("Extract %s as variable name: ", node.path),
    default = default_name,
  }, function(input)
    local var_name = Utils.trim(input or "")
    if var_name == "" then return end
    var_name = var_name:gsub("[^%w_%-]", "_")

    local directive = string.format("# @env-json-key %s = %s", var_name, node.path)
    local res = SourceEdit.insert_directives(resp, { directive })

    -- Also export immediately into session globals so user can consume {{var_name}} right away
    local val = JsonCursor.value_for_copy(node)
    Store.set_global(var_name, val, {
      req_name = (resp.request_ref and resp.request_ref.explicit_name) or resp.name or "response",
      path = node.path,
      type = "json",
    })

    if res.ok then
      if res.inserted > 0 then
        vim.notify(string.format("Nuntio: inserted `%s` and exported {{%s}}", directive, var_name), vim.log.levels.INFO)
      else
        vim.notify(string.format("Nuntio: directive already present; updated session variable {{%s}}", var_name), vim.log.levels.INFO)
      end
    else
      copy_to_registers(directive)
      vim.notify(string.format("Nuntio: exported {{%s}} and copied `%s` to clipboard", var_name, directive), vim.log.levels.INFO)
    end
  end)
end

--- Run "Copy chain reference" workflow (`{{req.response.body.$.path}}`).
---@param node NuntioJsonNode
---@param resp NuntioStoredResponse
function M.action_copy_chain_ref(node, resp)
  local req_name, added = SourceEdit.ensure_request_name(resp)
  local ref_str = string.format("{{%s.response.body.%s}}", req_name, node.path)
  copy_to_registers(ref_str)
  if added then
    vim.notify(string.format("Nuntio: added `# @name %s` and copied `%s`", req_name, ref_str), vim.log.levels.INFO)
  else
    vim.notify("Nuntio: copied chain reference `" .. ref_str .. "`", vim.log.levels.INFO)
  end
end

--- Run "Filter response" workflow (single path or array sibling projection).
---@param node NuntioJsonNode
---@param resp NuntioStoredResponse
function M.action_filter_field(node, resp)
  local View = require("nuntio.ui.view")
  local apply = function(query)
    if not query or query == "" then return end
    Session.set_filter(query, resp)
    View.refresh(true)
    vim.notify("Nuntio: applied filter `" .. query .. "`", vim.log.levels.INFO)
  end

  if node.sibling_jq and vim.fn.executable("jq") == 1 then
    local choices = {
      { label = "This field only:       " .. node.path, query = node.path },
      { label = "All array items (jq):  " .. node.sibling_jq, query = node.sibling_jq },
    }
    vim.ui.select(choices, {
      prompt = "Filter response:",
      format_item = function(item) return item.label end,
    }, function(choice)
      if choice then apply(choice.query) end
    end)
  else
    apply(node.path)
  end
end

--- Open contextual JSON action menu at cursor (or fall back to Tree Explorer if not on a JSON field).
function M.open_actions()
  M.close_menu()

  local resp = Session.get_selected()
  if not resp then
    vim.notify("Nuntio: no responses available.", vim.log.levels.INFO)
    return
  end

  -- If caller is not in the response buffer, open the full interactive JSON Tree Explorer directly
  local cur_buf = vim.api.nvim_get_current_buf()
  if cur_buf ~= Session.state.bufnr then
    M.open_tree()
    return
  end

  local node, ctx, tree = M.get_node_at_cursor()
  if not ctx or not tree then
    vim.notify("Nuntio: current response view does not contain valid JSON.", vim.log.levels.INFO)
    return
  end
  if not node then
    -- Cursor is in headers region of All view -> open tree explorer
    M.open_tree()
    return
  end

  Highlights.setup()
  local sep = Format.symbol("sep")
  local preview = JsonCursor.preview_value(node, 44)
  local status_str = Format.format_status(resp, true)

  local lines = {}
  local marks = {}
  local function add(text, hl)
    table.insert(lines, text)
    if hl then
      table.insert(marks, { row = #lines - 1, col = 0, end_col = #text, hl = hl })
    end
  end

  add(" " .. node.path, "NuntioExplorerPath")
  local meta_line = " " .. node.kind .. sep .. preview
  table.insert(lines, meta_line)
  table.insert(marks, { row = #lines - 1, col = 1, end_col = 1 + #node.kind, hl = "NuntioExplorerType" })
  table.insert(marks, { row = #lines - 1, col = 1 + #node.kind, end_col = #meta_line, hl = "Comment" })
  add("")

  local actions = {
    { key = "y", label = "Copy JSONPath", hint = node.path, fn = function()
      M.close_menu()
      copy_to_registers(node.path)
      vim.notify("Nuntio: copied JSONPath `" .. node.path .. "`", vim.log.levels.INFO)
    end },
    { key = "v", label = "Copy value", hint = preview, fn = function()
      M.close_menu()
      copy_to_registers(JsonCursor.value_for_copy(node))
      vim.notify("Nuntio: copied value for `" .. node.path .. "`", vim.log.levels.INFO)
    end },
    { key = "a", label = "Create # @assert", hint = "insert into request", fn = function()
      M.close_menu()
      M.action_create_assert(node, resp)
    end },
    { key = "e", label = "Extract variable", hint = "# @env-json-key", fn = function()
      M.close_menu()
      M.action_extract_var(node, resp)
    end },
    { key = "c", label = "Copy chain reference", hint = "{{req.response.body...}}", fn = function()
      M.close_menu()
      M.action_copy_chain_ref(node, resp)
    end },
    { key = "f", label = "Filter response", hint = node.sibling_jq or node.path, fn = function()
      M.close_menu()
      M.action_filter_field(node, resp)
    end },
    { key = "t", label = "Open JSON Tree Explorer", hint = "browse all fields", fn = function()
      M.close_menu()
      M.open_tree(node.path)
    end },
  }

  for _, act in ipairs(actions) do
    local pad = math.max(2, 24 - #act.label)
    local hint_short = Format.truncate_display(act.hint, 28)
    local l = string.format("  %s   %s%s%s", act.key, act.label, string.rep(" ", pad), hint_short)
    table.insert(lines, l)
    local row = #lines - 1
    table.insert(marks, { row = row, col = 2, end_col = 3, hl = "NuntioHelpKey" })
    table.insert(marks, { row = row, col = 6, end_col = 6 + #act.label, hl = "NuntioHelpDesc" })
    table.insert(marks, { row = row, col = 6 + #act.label + pad, end_col = #l, hl = "Comment" })
  end

  local max_w = 46
  for _, l in ipairs(lines) do
    local w = vim.fn.strdisplaywidth(l)
    if w > max_w then max_w = w end
  end
  local width = math.min(math.max(44, max_w + 2), math.max(30, vim.o.columns - 6))
  local height = math.min(#lines, math.max(6, vim.o.lines - 6))

  local buf = vim.api.nvim_create_buf(false, true)
  vim.b[buf].nuntio_buffer_kind = "explorer_menu"
  vim.api.nvim_set_option_value("buftype", "nofile", { buf = buf })
  vim.api.nvim_set_option_value("bufhidden", "wipe", { buf = buf })
  vim.api.nvim_set_option_value("swapfile", false, { buf = buf })
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, lines)
  for _, m in ipairs(marks) do
    pcall(vim.api.nvim_buf_set_extmark, buf, menu_ns, m.row, m.col, {
      end_col = m.end_col,
      hl_group = m.hl,
    })
  end
  vim.api.nvim_set_option_value("modifiable", false, { buf = buf })
  vim.api.nvim_set_option_value("filetype", "nuntio_json_menu", { buf = buf })

  local win = vim.api.nvim_open_win(buf, true, {
    relative = "editor",
    width = width,
    height = height,
    row = math.max(0, math.floor((vim.o.lines - height) / 2) - 1),
    col = math.max(0, math.floor((vim.o.columns - width) / 2)),
    style = "minimal",
    border = "rounded",
    title = " JSON Explorer" .. sep .. status_str .. " ",
    title_pos = "center",
    footer = " press action key" .. sep .. "q / Esc Close ",
    footer_pos = "right",
  })
  vim.api.nvim_set_option_value("cursorline", true, { scope = "local", win = win })
  M.menu_winid = win

  -- Place cursor on first action row (row 4, 1-based)
  pcall(vim.api.nvim_win_set_cursor, win, { 4, 2 })

  for _, act in ipairs(actions) do
    vim.keymap.set("n", act.key, act.fn, { buffer = buf, nowait = true, silent = true, desc = "Nuntio: " .. act.label })
  end
  vim.keymap.set("n", "<CR>", function()
    local cur_row = vim.api.nvim_win_get_cursor(win)[1]
    local idx = cur_row - 3
    if actions[idx] then
      actions[idx].fn()
    end
  end, { buffer = buf, nowait = true, silent = true, desc = "Nuntio: Run selected JSON action" })

  for _, close_k in ipairs({ "q", "<Esc>" }) do
    vim.keymap.set("n", close_k, M.close_menu, { buffer = buf, nowait = true, silent = true })
  end

  local group = vim.api.nvim_create_augroup("NuntioJsonMenu", { clear = true })
  vim.api.nvim_create_autocmd({ "BufLeave", "WinClosed" }, {
    group = group,
    buffer = buf,
    once = true,
    callback = function()
      M.close_menu()
    end,
  })
end

--- Open the full interactive collapsible JSON Tree Explorer for the selected response.
---@param focus_path? string Optional JSONPath to expand & focus initially
function M.open_tree(focus_path)
  M.close_tree()

  local resp = Session.get_selected()
  if not resp then
    vim.notify("Nuntio: no responses available.", vim.log.levels.INFO)
    return
  end

  local raw_body = resp.body or ""
  local active_filter = Session.get_filter(resp)
  if active_filter and active_filter ~= "" then
    local ok, filtered = require("nuntio.ui.filter").eval(raw_body, active_filter)
    if ok then
      raw_body = filtered
    end
  end

  local formatted = Utils.format_json(raw_body)
  local tree = JsonCursor.parse_tree(formatted)
  if not tree then
    vim.notify("Nuntio: selected response body is not valid JSON.", vim.log.levels.INFO)
    return
  end

  Highlights.setup()
  local sep = Format.symbol("sep")
  local expanded = { ["$"] = true }

  -- Expand first level by default for immediate scannability
  for _, ch in ipairs(tree.children) do
    if ch.kind == "object" or ch.kind == "array" then
      expanded[ch.path] = true
    end
  end

  -- Expand ancestors of focus_path if specified
  if focus_path then
    local function expand_to(node)
      if node.path == focus_path then
        return true
      end
      for _, ch in ipairs(node.children) do
        if expand_to(ch) then
          expanded[node.path] = true
          return true
        end
      end
      return false
    end
    expand_to(tree)
  end

  local visible_nodes = {}
  local buf = vim.api.nvim_create_buf(false, true)
  vim.b[buf].nuntio_buffer_kind = "explorer_tree"
  vim.api.nvim_set_option_value("buftype", "nofile", { buf = buf })
  vim.api.nvim_set_option_value("bufhidden", "wipe", { buf = buf })
  vim.api.nvim_set_option_value("swapfile", false, { buf = buf })
  vim.api.nvim_set_option_value("filetype", "nuntio_json_tree", { buf = buf })

  local width = math.min(math.max(56, math.floor(vim.o.columns * 0.65)), math.max(36, vim.o.columns - 6))
  local height = math.min(math.max(14, math.floor(vim.o.lines * 0.72)), math.max(10, vim.o.lines - 6))

  local win = vim.api.nvim_open_win(buf, true, {
    relative = "editor",
    width = width,
    height = height,
    row = math.max(0, math.floor((vim.o.lines - height) / 2) - 1),
    col = math.max(0, math.floor((vim.o.columns - width) / 2)),
    style = "minimal",
    border = "rounded",
    title = " JSON Explorer" .. sep .. Format.format_status(resp, true) .. " ",
    title_pos = "center",
    footer = " y Path" .. sep .. "v Value" .. sep .. "a Assert" .. sep .. "e Var" .. sep .. "c Chain" .. sep .. "f Filter" .. sep .. "q Close ",
    footer_pos = "center",
  })
  vim.api.nvim_set_option_value("cursorline", true, { scope = "local", win = win })
  vim.api.nvim_set_option_value("wrap", false, { scope = "local", win = win })
  M.tree_winid = win

  local open_sym = Format.icons_enabled() and "▾ " or "- "
  local closed_sym = Format.icons_enabled() and "▸ " or "+ "
  local leaf_sym = "  "

  local function render_tree(target_path)
    if not vim.api.nvim_buf_is_valid(buf) then return end
    visible_nodes = {}
    local lines = {}
    local marks = {}

    -- Row 1 (index 1): live path breadcrumb header, Row 2: blank separator
    table.insert(lines, " $")
    table.insert(marks, { row = 0, col = 1, end_col = 2, hl = "NuntioExplorerPath" })
    table.insert(lines, " " .. string.rep(Format.icons_enabled() and "─" or "-", math.max(12, width - 2)))
    table.insert(marks, { row = 1, col = 1, end_col = #lines[2], hl = "NuntioResponseRule" })

    local function emit_node(node, depth)
      local indent = string.rep("  ", depth)
      local is_container = (node.kind == "object" or node.kind == "array")
      local is_exp = expanded[node.path] == true
      local prefix = is_container and (is_exp and open_sym or closed_sym) or leaf_sym

      local label
      if node.key ~= nil then
        label = node.key
      elseif node.index ~= nil then
        label = "[" .. tostring(node.index) .. "]"
      else
        label = "$"
      end

      local preview = JsonCursor.preview_value(node, math.max(16, width - #indent - #label - 10))
      local row_text
      local row_idx = #lines
      if is_container then
        row_text = string.format(" %s%s%s %s", indent, prefix, label, preview)
        table.insert(lines, row_text)
        local key_start = 1 + #indent + #prefix
        table.insert(marks, { row = row_idx, col = key_start, end_col = key_start + #label, hl = "NuntioExplorerKey" })
        table.insert(marks, { row = row_idx, col = key_start + #label + 1, end_col = #row_text, hl = "NuntioExplorerType" })
      else
        row_text = string.format(" %s%s%s: %s", indent, prefix, label, preview)
        table.insert(lines, row_text)
        local key_start = 1 + #indent + #prefix
        table.insert(marks, { row = row_idx, col = key_start, end_col = key_start + #label, hl = "NuntioExplorerKey" })
        local val_hl = node.kind == "string" and "String"
          or node.kind == "number" and "Number"
          or node.kind == "boolean" and "Boolean"
          or "Constant"
        table.insert(marks, { row = row_idx, col = key_start + #label + 2, end_col = #row_text, hl = val_hl })
      end

      visible_nodes[row_idx + 1] = node -- keyed by 1-based buffer line number

      if is_container and is_exp then
        for _, ch in ipairs(node.children) do
          emit_node(ch, depth + 1)
        end
      end
    end

    emit_node(tree, 0)

    vim.api.nvim_set_option_value("modifiable", true, { buf = buf })
    vim.api.nvim_buf_set_lines(buf, 0, -1, false, lines)
    vim.api.nvim_buf_clear_namespace(buf, tree_ns, 0, -1)
    for _, m in ipairs(marks) do
      pcall(vim.api.nvim_buf_set_extmark, buf, tree_ns, m.row, m.col, {
        end_col = m.end_col,
        hl_group = m.hl,
      })
    end
    vim.api.nvim_set_option_value("modifiable", false, { buf = buf })

    if target_path then
      for lnum, n in pairs(visible_nodes) do
        if n.path == target_path then
          pcall(vim.api.nvim_win_set_cursor, win, { lnum, 0 })
          break
        end
      end
    end
  end

  local function current_node()
    if not vim.api.nvim_win_is_valid(win) then return nil end
    local lnum = vim.api.nvim_win_get_cursor(win)[1]
    return visible_nodes[lnum]
  end

  local function update_breadcrumb()
    if not vim.api.nvim_buf_is_valid(buf) then return end
    local n = current_node()
    local text = " " .. (n and n.path or "$")
    vim.api.nvim_set_option_value("modifiable", true, { buf = buf })
    vim.api.nvim_buf_set_lines(buf, 0, 1, false, { text })
    vim.api.nvim_buf_clear_namespace(buf, tree_ns, 0, 1)
    pcall(vim.api.nvim_buf_set_extmark, buf, tree_ns, 0, 1, {
      end_col = #text,
      hl_group = "NuntioExplorerPath",
    })
    vim.api.nvim_set_option_value("modifiable", false, { buf = buf })
  end

  render_tree(focus_path or "$")
  if not focus_path then
    pcall(vim.api.nvim_win_set_cursor, win, { 3, 0 })
  end
  update_breadcrumb()

  local group = vim.api.nvim_create_augroup("NuntioJsonTree", { clear = true })
  vim.api.nvim_create_autocmd("CursorMoved", {
    group = group,
    buffer = buf,
    callback = update_breadcrumb,
  })
  vim.api.nvim_create_autocmd("WinClosed", {
    group = group,
    pattern = tostring(win),
    once = true,
    callback = function()
      M.tree_winid = nil
    end,
  })

  local function map(lhs, fn, desc)
    vim.keymap.set("n", lhs, fn, { buffer = buf, nowait = true, silent = true, desc = "Nuntio: " .. desc })
  end

  local function toggle_node()
    local n = current_node()
    if not n then return end
    if n.kind == "object" or n.kind == "array" then
      expanded[n.path] = not expanded[n.path]
      render_tree(n.path)
      update_breadcrumb()
    end
  end

  map("<CR>", toggle_node, "Expand / collapse node")
  map("<Space>", toggle_node, "Expand / collapse node")
  map("l", function()
    local n = current_node()
    if n and (n.kind == "object" or n.kind == "array") and not expanded[n.path] then
      expanded[n.path] = true
      render_tree(n.path)
      update_breadcrumb()
    end
  end, "Expand node")
  map("h", function()
    local n = current_node()
    if not n then return end
    if (n.kind == "object" or n.kind == "array") and expanded[n.path] and n.path ~= "$" then
      expanded[n.path] = false
      render_tree(n.path)
      update_breadcrumb()
    elseif n.parent then
      render_tree(n.parent.path)
      update_breadcrumb()
    end
  end, "Collapse node or jump to parent")
  map("zR", function()
    local expanded_count = 0
    local function exp_all(n, d)
      if d > 6 or expanded_count >= 1500 then return end
      if n.kind == "object" or n.kind == "array" then
        expanded[n.path] = true
        expanded_count = expanded_count + 1
        for _, ch in ipairs(n.children) do exp_all(ch, d + 1) end
      end
    end
    local cur = current_node()
    exp_all(tree, 0)
    render_tree(cur and cur.path or "$")
    update_breadcrumb()
  end, "Expand all JSON nodes")
  map("zM", function()
    expanded = { ["$"] = true }
    render_tree("$")
    update_breadcrumb()
  end, "Collapse all JSON nodes")

  map("y", function()
    local n = current_node()
    if not n then return end
    copy_to_registers(n.path)
    vim.notify("Nuntio: copied JSONPath `" .. n.path .. "`", vim.log.levels.INFO)
  end, "Copy JSONPath")
  map("v", function()
    local n = current_node()
    if not n then return end
    copy_to_registers(JsonCursor.value_for_copy(n))
    vim.notify("Nuntio: copied value for `" .. n.path .. "`", vim.log.levels.INFO)
  end, "Copy field value")
  map("a", function()
    local n = current_node()
    if not n then return end
    M.close_tree()
    M.action_create_assert(n, resp)
  end, "Create # @assert")
  map("e", function()
    local n = current_node()
    if not n then return end
    M.close_tree()
    M.action_extract_var(n, resp)
  end, "Extract # @env-json-key variable")
  map("c", function()
    local n = current_node()
    if not n then return end
    M.close_tree()
    M.action_copy_chain_ref(n, resp)
  end, "Copy chain reference")
  map("f", function()
    local n = current_node()
    if not n then return end
    M.close_tree()
    M.action_filter_field(n, resp)
  end, "Filter response")
  map("gd", function()
    local n = current_node()
    if not n then return end
    M.close_tree()
    local View = require("nuntio.ui.view")
    if not Session.is_showing_response(true) then
      View.open({ focus = true })
    else
      View.focus()
    end
    local ctx = View.get_json_body_context()
    if ctx and Session.state.winid and vim.api.nvim_win_is_valid(Session.state.winid) then
      local target_lnum = (ctx.body_start_row or 0) + n.entry_start_line + 1
      pcall(vim.api.nvim_win_set_cursor, Session.state.winid, { target_lnum, n.entry_start_col })
    end
  end, "Jump to field in response buffer")
  map("q", M.close_tree, "Close JSON Explorer")
  map("<Esc>", M.close_tree, "Close JSON Explorer")
end

return M
