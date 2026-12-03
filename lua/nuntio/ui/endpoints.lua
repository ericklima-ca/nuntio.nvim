local Config = require("nuntio.config")
local Document = require("nuntio.parser.document")
local Format = require("nuntio.ui.format")
local Highlights = require("nuntio.ui.highlights")
local OpenApi = require("nuntio.openapi")
local OpenApiSpec = require("nuntio.openapi.spec")
local Runner = require("nuntio.runner")
local SourceEdit = require("nuntio.source_edit")
local Utils = require("nuntio.utils")

local M = {}

local list_ns = vim.api.nvim_create_namespace("nuntio_endpoints_list")
local prompt_ns = vim.api.nvim_create_namespace("nuntio_endpoints_prompt")

--- Execute an OpenAPI endpoint directly without requiring manual insertion first.
---@param ep NuntioOpenApiEndpoint
---@param target_buf integer
local function run_endpoint_now(ep, target_buf)
  local cfg = Config.get()
  local base_var = OpenApiSpec.detect_base_url_var(target_buf, (cfg.openapi and cfg.openapi.base_url_var) or "BASE")
  local use_literal = false
  local doc_vars = {}
  local shared_block = nil
  local buf_dir = vim.uv.cwd()

  if target_buf and vim.api.nvim_buf_is_valid(target_buf) and Utils.is_http_document(target_buf) then
    local bname = vim.api.nvim_buf_get_name(target_buf)
    if bname ~= "" and not bname:match("^nuntio://") then
      buf_dir = vim.fs.dirname(bname)
    end
    local existing_lines = vim.api.nvim_buf_get_lines(target_buf, 0, -1, false)
    local blocks, dv = Document.parse_document(existing_lines)
    doc_vars = dv or {}
    for _, b in ipairs(blocks) do
      if b.is_shared then
        shared_block = b
        break
      end
    end
  end

  if doc_vars[base_var] == nil and ep.base_url and ep.base_url ~= "" then
    -- Check if active env defines base_var; if not, fall back to spec server base_url so Ctrl-r works out of the box!
    local Env = require("nuntio.env")
    local env_vars = Env.resolve(buf_dir, target_buf)
    if not env_vars or env_vars[base_var] == nil then
      use_literal = true
    end
  end

  local req_lines = OpenApiSpec.generate_request_lines(ep, {
    base_url_var = base_var,
    use_literal_base_url = use_literal,
    bufnr = target_buf,
  })

  -- Add interactive `# @prompt` directives for any unresolved path parameters so Ctrl-r works smoothly
  local Env = require("nuntio.env")
  local env_vars = Env.resolve(buf_dir, target_buf) or {}
  local prompt_lines = {}
  for _, p in ipairs(ep.parameters or {}) do
    if p.in_loc == "path" and doc_vars[p.name] == nil and env_vars[p.name] == nil then
      table.insert(prompt_lines, string.format("# @prompt %s Path parameter %s: ", p.name, p.name))
    end
  end
  if #prompt_lines > 0 then
    local combined = { req_lines[1] }
    for _, pl in ipairs(prompt_lines) do table.insert(combined, pl) end
    for i = 2, #req_lines do table.insert(combined, req_lines[i]) end
    req_lines = combined
  end

  local parsed_blocks = Document.parse_document(req_lines)
  local block = parsed_blocks[1]
  if not block then
    vim.notify("Nuntio: could not construct executable request for " .. ep.id, vim.log.levels.ERROR)
    return
  end

  Runner.run_block(block, doc_vars, target_buf or 0, buf_dir, shared_block)
end

--- Build display rows grouped by tag for a filtered list of endpoints.
---@param spec NuntioOpenApiSpec
---@param query string
---@return table[] rows Each row is `{ kind = "tag", tag, count }` or `{ kind = "endpoint", ep = NuntioOpenApiEndpoint }`
local function build_grouped_rows(spec, query)
  local q = Utils.trim(query or ""):lower()
  local terms = {}
  for w in q:gmatch("%S+") do
    table.insert(terms, w)
  end

  local function matches(ep)
    if #terms == 0 then return true end
    local hay = string.lower(table.concat({
      ep.method or "",
      ep.path or "",
      ep.summary or "",
      ep.operation_id or "",
      table.concat(ep.tags or {}, " "),
    }, " "))
    for _, t in ipairs(terms) do
      if not hay:find(t, 1, true) then
        return false
      end
    end
    return true
  end

  local rows = {}
  for _, tag in ipairs(spec.tag_order or {}) do
    local tag_eps = spec.by_tag[tag] or {}
    local matched = {}
    for _, ep in ipairs(tag_eps) do
      if matches(ep) then
        table.insert(matched, ep)
      end
    end
    if #matched > 0 then
      table.insert(rows, { kind = "tag", tag = tag, count = #matched })
      for _, ep in ipairs(matched) do
        table.insert(rows, { kind = "endpoint", ep = ep })
      end
    end
  end

  return rows
end

--- Open the interactive floating OpenAPI Endpoints browser (`:Nuntio endpoints`).
---@param spec NuntioOpenApiSpec
---@param target_buf integer
function M.open_picker(spec, target_buf)
  if not spec or not spec.endpoints or #spec.endpoints == 0 then
    vim.notify("Nuntio OpenAPI: specification contains no endpoints.", vim.log.levels.WARN)
    return
  end

  Highlights.setup()
  local sep = Format.symbol("sep")
  local cfg = Config.get()
  local base_var = OpenApiSpec.detect_base_url_var(target_buf, (cfg.openapi and cfg.openapi.base_url_var) or "BASE")

  local show_preview = vim.o.columns >= 96
  local rows = build_grouped_rows(spec, "")
  local selected_row = 1
  for i, r in ipairs(rows) do
    if r.kind == "endpoint" then
      selected_row = i
      break
    end
  end

  local prompt_buf = vim.api.nvim_create_buf(false, true)
  local list_buf = vim.api.nvim_create_buf(false, true)
  local prev_buf = vim.api.nvim_create_buf(false, true)

  for _, b in ipairs({ prompt_buf, list_buf, prev_buf }) do
    vim.b[b].nuntio_buffer_kind = "preview"
    vim.api.nvim_set_option_value("buftype", "nofile", { buf = b })
    vim.api.nvim_set_option_value("bufhidden", "wipe", { buf = b })
    vim.api.nvim_set_option_value("swapfile", false, { buf = b })
  end

  local prompt_win, list_win, prev_win

  local function compute_layout()
    local total_w = math.min(math.max(60, math.floor(vim.o.columns * 0.86)), math.max(40, vim.o.columns - 4))
    local total_h = math.min(math.max(14, math.floor(vim.o.lines * 0.76)), math.max(10, vim.o.lines - 6))
    local start_row = math.max(1, math.floor((vim.o.lines - total_h) / 2) - 1)
    local start_col = math.max(0, math.floor((vim.o.columns - total_w) / 2))

    local list_w = show_preview and math.floor(total_w * 0.52) or total_w
    local prev_w = show_preview and math.max(20, total_w - list_w - 2) or 0
    local body_h = math.max(8, total_h - 3)
    return {
      total_w = total_w,
      start_row = start_row,
      start_col = start_col,
      list_w = list_w,
      prev_w = prev_w,
      body_h = body_h,
    }
  end

  local title_ver = spec.version ~= "" and (" v" .. spec.version) or ""
  local picker_title = string.format(" %s%s (%d endpoints) ", Format.truncate_display(spec.title, 36), title_ver, #spec.endpoints)
  local footer_text = " Enter Insert" .. sep .. "Ctrl-r Run" .. sep .. "Ctrl-p Preview" .. sep .. "Ctrl-y Copy" .. sep .. "Esc Close "

  local function close_all()
    pcall(vim.cmd, "stopinsert")
    for _, w in ipairs({ prompt_win, list_win, prev_win }) do
      if w and vim.api.nvim_win_is_valid(w) then
        pcall(vim.api.nvim_win_close, w, true)
      end
    end
    prompt_win, list_win, prev_win = nil, nil, nil
  end

  local function current_endpoint()
    local r = rows[selected_row]
    if r and r.kind == "endpoint" then
      return r.ep
    end
    return nil
  end

  local function render_preview()
    if not show_preview or not prev_buf or not vim.api.nvim_buf_is_valid(prev_buf) then
      return
    end
    local ep = current_endpoint()
    vim.api.nvim_set_option_value("modifiable", true, { buf = prev_buf })
    if not ep then
      vim.api.nvim_buf_set_lines(prev_buf, 0, -1, false, { "", "  No endpoints match current filter." })
      vim.api.nvim_set_option_value("filetype", "text", { buf = prev_buf })
    else
      local req_lines = OpenApiSpec.generate_request_lines(ep, {
        base_url_var = base_var,
        bufnr = target_buf,
      })
      local lines = {}
      for _, l in ipairs(req_lines) do
        table.insert(lines, l)
      end
      if ep.description and ep.description ~= "" and ep.description ~= ep.summary then
        table.insert(lines, "")
        table.insert(lines, "# " .. string.rep("─", 36))
        for _, dl in ipairs(Utils.split_lines(ep.description)) do
          table.insert(lines, "# " .. dl)
        end
      end
      if ep.parameters and #ep.parameters > 0 then
        table.insert(lines, "")
        table.insert(lines, "# Parameters:")
        for _, p in ipairs(ep.parameters) do
          local req = p.required and " (required)" or ""
          table.insert(lines, string.format("#   %s [%s: %s]%s", p.name, p.in_loc, OpenApiSpec.describe_type(p.schema), req))
        end
      end
      vim.api.nvim_buf_set_lines(prev_buf, 0, -1, false, lines)
      vim.api.nvim_set_option_value("filetype", "http", { buf = prev_buf })
    end
    vim.api.nvim_set_option_value("modifiable", false, { buf = prev_buf })
  end

  local function render_list()
    if not list_buf or not vim.api.nvim_buf_is_valid(list_buf) then return end
    local layout = compute_layout()
    local list_w = layout.list_w
    local display = {}
    local marks = {}

    if #rows == 0 then
      table.insert(display, "")
      table.insert(display, "  No matching OpenAPI endpoints")
      table.insert(marks, { row = 1, col = 2, end_col = #display[2], hl = "Comment" })
    else
      local sel_mark = Format.icons_enabled() and "▸ " or "> "
      for i, r in ipairs(rows) do
        local row_idx = #display
        if r.kind == "tag" then
          local count_lbl = string.format("%d %s", r.count, r.count == 1 and "endpoint" or "endpoints")
          local tag_line = string.format(" %s  %s", r.tag, count_lbl)
          table.insert(display, tag_line)
          table.insert(marks, { row = row_idx, col = 1, end_col = 1 + #r.tag, hl = "NuntioTag" })
          table.insert(marks, { row = row_idx, col = 1 + #r.tag + 2, end_col = #tag_line, hl = "Comment" })
        else
          local ep = r.ep
          local is_sel = (i == selected_row)
          local prefix = is_sel and (" " .. sel_mark) or "   "
          local method_pad = string.format("%-6s", ep.method)
          local summary = ep.summary or ""
          if ep.deprecated then
            summary = "[deprecated] " .. summary
          end
          local path_budget = math.max(14, math.floor((list_w - #prefix - 9) * 0.58))
          local short_path = Format.truncate_display(ep.path, path_budget, "middle")
          local sum_budget = math.max(0, list_w - #prefix - 8 - vim.fn.strdisplaywidth(short_path) - 3)
          local short_sum = sum_budget >= 6 and Format.truncate_display(summary, sum_budget) or ""

          local line
          if short_sum ~= "" then
            line = string.format("%s%s %s  %s", prefix, method_pad, short_path, short_sum)
          else
            line = string.format("%s%s %s", prefix, method_pad, short_path)
          end
          table.insert(display, line)

          local m_start = #prefix
          local m_end = m_start + #ep.method
          table.insert(marks, { row = row_idx, col = m_start, end_col = m_end, hl = Highlights.get_method_hl(ep.method) })
          local p_start = m_start + 7
          local p_end = p_start + #short_path
          table.insert(marks, { row = row_idx, col = p_start, end_col = p_end, hl = ep.deprecated and "NuntioDeprecated" or (is_sel and "NuntioPickerSelected" or "Normal") })
          if short_sum ~= "" then
            table.insert(marks, { row = row_idx, col = p_end + 2, end_col = #line, hl = ep.deprecated and "NuntioDeprecated" or "Comment" })
          end
          if is_sel then
            table.insert(marks, { row = row_idx, col = 0, end_col = 0, line_hl = "CursorLine" })
          end
        end
      end
    end

    vim.api.nvim_set_option_value("modifiable", true, { buf = list_buf })
    vim.api.nvim_buf_set_lines(list_buf, 0, -1, false, display)
    vim.api.nvim_buf_clear_namespace(list_buf, list_ns, 0, -1)
    for _, m in ipairs(marks) do
      if m.line_hl then
        pcall(vim.api.nvim_buf_set_extmark, list_buf, list_ns, m.row, 0, {
          line_hl_group = m.line_hl,
          priority = 90,
        })
      else
        pcall(vim.api.nvim_buf_set_extmark, list_buf, list_ns, m.row, m.col, {
          end_col = m.end_col,
          hl_group = m.hl,
          priority = 110,
        })
      end
    end
    vim.api.nvim_set_option_value("modifiable", false, { buf = list_buf })

    if list_win and vim.api.nvim_win_is_valid(list_win) and #rows > 0 then
      local target_l = math.max(1, math.min(#display, selected_row))
      pcall(vim.api.nvim_win_set_cursor, list_win, { target_l, 0 })
    end

    render_preview()
  end

  local function open_or_update_windows()
    local layout = compute_layout()

    if not prompt_win or not vim.api.nvim_win_is_valid(prompt_win) then
      prompt_win = vim.api.nvim_open_win(prompt_buf, true, {
        relative = "editor",
        row = layout.start_row,
        col = layout.start_col,
        width = layout.total_w,
        height = 1,
        style = "minimal",
        border = "rounded",
        title = picker_title,
        title_pos = "center",
      })
      pcall(vim.api.nvim_buf_set_extmark, prompt_buf, prompt_ns, 0, 0, {
        virt_text = { { "> ", "NuntioHelpKey" } },
        virt_text_pos = "inline",
      })
    else
      pcall(vim.api.nvim_win_set_config, prompt_win, {
        relative = "editor",
        row = layout.start_row,
        col = layout.start_col,
        width = layout.total_w,
        height = 1,
      })
    end

    if not list_win or not vim.api.nvim_win_is_valid(list_win) then
      list_win = vim.api.nvim_open_win(list_buf, false, {
        relative = "editor",
        row = layout.start_row + 3,
        col = layout.start_col,
        width = layout.list_w,
        height = layout.body_h,
        style = "minimal",
        border = "rounded",
        footer = footer_text,
        footer_pos = "center",
      })
      vim.api.nvim_set_option_value("wrap", false, { scope = "local", win = list_win })
    else
      pcall(vim.api.nvim_win_set_config, list_win, {
        relative = "editor",
        row = layout.start_row + 3,
        col = layout.start_col,
        width = layout.list_w,
        height = layout.body_h,
      })
    end

    if show_preview and layout.prev_w >= 20 then
      if not prev_win or not vim.api.nvim_win_is_valid(prev_win) then
        prev_win = vim.api.nvim_open_win(prev_buf, false, {
          relative = "editor",
          row = layout.start_row + 3,
          col = layout.start_col + layout.list_w + 2,
          width = layout.prev_w,
          height = layout.body_h,
          style = "minimal",
          border = "rounded",
          title = " Generated Request Preview ",
          title_pos = "center",
        })
        vim.api.nvim_set_option_value("wrap", true, { scope = "local", win = prev_win })
      else
        pcall(vim.api.nvim_win_set_config, prev_win, {
          relative = "editor",
          row = layout.start_row + 3,
          col = layout.start_col + layout.list_w + 2,
          width = layout.prev_w,
          height = layout.body_h,
        })
      end
    elseif prev_win and vim.api.nvim_win_is_valid(prev_win) then
      pcall(vim.api.nvim_win_close, prev_win, true)
      prev_win = nil
    end
  end

  local function move_selection(delta)
    if #rows == 0 then return end
    local idx = selected_row
    for _ = 1, #rows do
      idx = idx + delta
      if idx > #rows then idx = 1
      elseif idx < 1 then idx = #rows end
      if rows[idx] and rows[idx].kind == "endpoint" then
        selected_row = idx
        render_list()
        return
      end
    end
  end

  local function do_insert()
    local ep = current_endpoint()
    if not ep then return end
    close_all()
    local req_lines = OpenApiSpec.generate_request_lines(ep, {
      base_url_var = base_var,
      bufnr = target_buf,
    })
    local buf, lnum = SourceEdit.insert_request_block(req_lines, target_buf)
    vim.notify(string.format("Nuntio: inserted `%s %s` at line %d", ep.method, ep.path, lnum), vim.log.levels.INFO)
    return buf
  end

  local function do_run()
    local ep = current_endpoint()
    if not ep then return end
    close_all()
    run_endpoint_now(ep, target_buf)
  end

  local function do_copy()
    local ep = current_endpoint()
    if not ep then return end
    close_all()
    local req_lines = OpenApiSpec.generate_request_lines(ep, {
      base_url_var = base_var,
      bufnr = target_buf,
    })
    local text = table.concat(req_lines, "\n")
    vim.fn.setreg("+", text)
    vim.fn.setreg('"', text)
    vim.notify(string.format("Nuntio: copied `%s %s` request to clipboard", ep.method, ep.path), vim.log.levels.INFO)
  end

  local function toggle_preview()
    show_preview = not show_preview
    open_or_update_windows()
    render_list()
  end

  open_or_update_windows()
  render_list()

  -- Live filtering as user types in prompt
  local group = vim.api.nvim_create_augroup("NuntioEndpointsPicker", { clear = true })
  vim.api.nvim_create_autocmd({ "TextChangedI", "TextChanged" }, {
    group = group,
    buffer = prompt_buf,
    callback = function()
      local q = vim.api.nvim_buf_get_lines(prompt_buf, 0, 1, false)[1] or ""
      rows = build_grouped_rows(spec, q)
      selected_row = 1
      for i, r in ipairs(rows) do
        if r.kind == "endpoint" then
          selected_row = i
          break
        end
      end
      render_list()
    end,
  })

  vim.api.nvim_create_autocmd("WinClosed", {
    group = group,
    pattern = tostring(prompt_win),
    once = true,
    callback = function()
      for _, w in ipairs({ list_win, prev_win }) do
        if w and vim.api.nvim_win_is_valid(w) then
          pcall(vim.api.nvim_win_close, w, true)
        end
      end
      prompt_win, list_win, prev_win = nil, nil, nil
    end,
  })

  local function map_both(lhs, fn, desc)
    vim.keymap.set({ "i", "n" }, lhs, fn, { buffer = prompt_buf, nowait = true, silent = true, desc = "Nuntio: " .. desc })
  end

  map_both("<Down>", function() move_selection(1) end, "Next endpoint")
  map_both("<Up>", function() move_selection(-1) end, "Previous endpoint")
  map_both("<C-n>", function() move_selection(1) end, "Next endpoint")
  map_both("<C-p>", toggle_preview, "Toggle preview pane")
  map_both("<C-j>", function() move_selection(1) end, "Next endpoint")
  map_both("<C-k>", function() move_selection(-1) end, "Previous endpoint")
  map_both("<CR>", do_insert, "Insert generated request")
  map_both("<C-r>", do_run, "Run endpoint immediately")
  map_both("<C-e>", do_run, "Run endpoint immediately")
  map_both("<C-y>", do_copy, "Copy generated request")
  map_both("<Esc>", close_all, "Close endpoints picker")
  vim.keymap.set("n", "q", close_all, { buffer = prompt_buf, nowait = true, silent = true })
  vim.keymap.set("n", "j", function() move_selection(1) end, { buffer = prompt_buf, nowait = true, silent = true })
  vim.keymap.set("n", "k", function() move_selection(-1) end, { buffer = prompt_buf, nowait = true, silent = true })

  -- Also allow clean navigation/close if user clicks into list or preview window
  for _, b in ipairs({ list_buf, prev_buf }) do
    vim.keymap.set("n", "q", close_all, { buffer = b, nowait = true, silent = true })
    vim.keymap.set("n", "<Esc>", close_all, { buffer = b, nowait = true, silent = true })
    vim.keymap.set("n", "<CR>", do_insert, { buffer = b, nowait = true, silent = true })
    vim.keymap.set("n", "<C-r>", do_run, { buffer = b, nowait = true, silent = true })
    vim.keymap.set("n", "<C-p>", toggle_preview, { buffer = b, nowait = true, silent = true })
    vim.keymap.set("n", "<C-y>", do_copy, { buffer = b, nowait = true, silent = true })
  end
  vim.keymap.set("n", "j", function() move_selection(1) end, { buffer = list_buf, nowait = true, silent = true })
  vim.keymap.set("n", "k", function() move_selection(-1) end, { buffer = list_buf, nowait = true, silent = true })

  vim.cmd("startinsert")
end

--- Format an OpenAPI error message cleanly without duplicating the `OpenAPI:` prefix.
---@param err any
---@return string
local function format_openapi_err(err)
  local msg = tostring(err or "failed to load specification")
  if msg:match("^Nuntio%s") then return msg end
  if msg:match("^OpenAPI:") then return "Nuntio " .. msg end
  return "Nuntio OpenAPI: " .. msg
end

--- Entry point for `:Nuntio endpoints [spec_path_or_url]`.
---@param source_override? string Optional path or URL to load directly
function M.open(source_override)
  local target_buf = vim.api.nvim_get_current_buf()
  local bname = vim.api.nvim_buf_get_name(target_buf)
  local base_dir = (bname ~= "" and not bname:match("^nuntio://")) and vim.fs.dirname(bname) or vim.uv.cwd()

  if source_override and Utils.trim(source_override) ~= "" then
    OpenApi.load(source_override, function(spec, err)
      if spec then
        M.open_picker(spec, target_buf)
      else
        vim.notify(format_openapi_err(err), vim.log.levels.ERROR)
      end
    end, { base_dir = base_dir })
    return
  end

  local spec, pending, meta = OpenApi.get_for_buffer(target_buf)
  if spec then
    M.open_picker(spec, target_buf)
    return
  end

  if meta and meta.kind == "untrusted" and meta.raw_url then
    -- Explicit user invocation of `:Nuntio endpoints` trusts & fetches the buffer's `# @openapi` URL
    vim.notify("Nuntio OpenAPI: fetching " .. Format.sanitize_url(meta.raw_url) .. "...", vim.log.levels.INFO)
    OpenApi.load_url(meta.raw_url, function(loaded, err)
      if loaded then
        M.open_picker(loaded, target_buf)
      else
        vim.notify(format_openapi_err(err), vim.log.levels.ERROR)
      end
    end, { trust = true })
    return
  end

  if (meta and meta.kind == "fetching" and meta.raw_url) or (pending and pending:match("^fetching ")) then
    local url = (meta and meta.raw_url) or pending:gsub("^fetching ", "")
    vim.notify("Nuntio OpenAPI: fetching " .. Format.sanitize_url(url) .. "...", vim.log.levels.INFO)
    OpenApi.load_url(url, function(loaded, err)
      if loaded then
        M.open_picker(loaded, target_buf)
      else
        vim.notify(format_openapi_err(err), vim.log.levels.ERROR)
      end
    end)
    return
  end

  if meta and meta.kind and meta.kind ~= "fetching" and meta.kind ~= "untrusted" then
    vim.notify(format_openapi_err(pending or meta.message), vim.log.levels.ERROR)
    return
  end

  -- Prompt user for a local path or Swagger/OpenAPI URL when none is auto-discovered
  vim.ui.input({
    prompt = "OpenAPI spec path or URL (e.g. ./openapi.json, ./openapi.yaml, https://.../openapi.json): ",
  }, function(input)
    local src = Utils.trim(input or "")
    if src == "" then return end
    if OpenApi.is_url(src) then
      vim.notify("Nuntio OpenAPI: fetching " .. Format.sanitize_url(src) .. "...", vim.log.levels.INFO)
    end
    OpenApi.load(src, function(loaded, err)
      if loaded then
        M.open_picker(loaded, target_buf)
      else
        vim.notify(format_openapi_err(err), vim.log.levels.ERROR)
      end
    end, { base_dir = base_dir })
  end)
end

return M
