local Config = require("nuntio.config")
local CurlImport = require("nuntio.parser.curl_import")
local Document = require("nuntio.parser.document")
local Env = require("nuntio.env")
local Grpc = require("nuntio.grpc")
local Pickers = require("nuntio.ui.pickers")
local Request = require("nuntio.request")
local Runner = require("nuntio.runner")
local Sensitive = require("nuntio.sensitive")
local Store = require("nuntio.store")
local Utils = require("nuntio.utils")
local View = require("nuntio.ui.view")

local M = {}

--- Setup nuntio
---@param opts? NuntioConfig
function M.setup(opts)
  Config.setup(opts)
  require("nuntio.ui.highlights").setup()
  require("nuntio.ui.dividers").setup()
  require("nuntio.lsp").setup()
  View.refresh_keymaps()
end

--- Get document lines from current buffer
---@param bufnr? integer
---@return string[]
local function get_buffer_lines(bufnr)
  bufnr = bufnr or vim.api.nvim_get_current_buf()
  return vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
end

--- Parse current buffer into blocks and shared block
---@param bufnr? integer
---@return NuntioBlock[] blocks, table<string, string> doc_vars, NuntioBlock|nil shared_block, NuntioBlock[] plans
local function parse_current(bufnr)
  bufnr = bufnr or vim.api.nvim_get_current_buf()
  local lines = get_buffer_lines(bufnr)
  local blocks, doc_vars, plans = Document.parse_document(lines)

  local shared_block = Document.find_shared_block(blocks)
  local runnable_blocks = {}

  for _, b in ipairs(blocks) do
    if not b.is_shared then
      table.insert(runnable_blocks, b)
    end
  end

  return runnable_blocks, doc_vars, shared_block, plans
end

--- Load plan block (`# @scenario` / `# @load-mix`) containing a line, if any
---@param plans NuntioBlock[]
---@param lnum integer
---@return NuntioBlock|nil
local function plan_at_line(plans, lnum)
  for _, p in ipairs(plans) do
    if lnum >= p.start_line and lnum <= p.end_line then
      return p
    end
  end
  return nil
end

--- Run request at cursor or visual selection
---@param range? { [1]: integer, [2]: integer }
function M.run(range)
  local bufnr = vim.api.nvim_get_current_buf()
  local buffer_dir = vim.fn.expand("%:p:h")
  if not buffer_dir or buffer_dir == "" then buffer_dir = vim.uv.cwd() end

  -- Check if visual mode
  local mode = vim.api.nvim_get_mode().mode
  if range or mode == "v" or mode == "V" or mode == "\22" then
    local start_lnum, end_lnum
    if range then
      start_lnum, end_lnum = range[1], range[2]
    else
      start_lnum = vim.fn.getpos("v")[2]
      end_lnum = vim.api.nvim_win_get_cursor(0)[1]
      vim.api.nvim_input("<Esc>")
    end
    if start_lnum > end_lnum then
      start_lnum, end_lnum = end_lnum, start_lnum
    end
    local lines = vim.api.nvim_buf_get_lines(bufnr, start_lnum - 1, end_lnum, false)
    local blocks = Document.parse_document(lines)
    if #blocks == 0 then
      vim.notify("Nuntio: no valid request found in selection.", vim.log.levels.WARN)
      return
    end
    -- Offset line numbers
    for _, b in ipairs(blocks) do
      b.start_line = b.start_line + start_lnum - 1
      b.end_line = b.end_line + start_lnum - 1
      b.icon_line = b.icon_line + start_lnum - 1
      if b.heading_line then b.heading_line = b.heading_line + start_lnum - 1 end
      if b.explicit_name_line then b.explicit_name_line = b.explicit_name_line + start_lnum - 1 end
    end
    local all_blocks, doc_vars, shared_block = parse_current(bufnr)
    Runner.run_queue(blocks, doc_vars, bufnr, buffer_dir, shared_block, nil, all_blocks)
    return
  end

  -- Normal mode: run request at cursor
  local lnum = vim.api.nvim_win_get_cursor(0)[1]
  local blocks, doc_vars, shared_block, plans = parse_current(bufnr)

  if plan_at_line(plans, lnum) then
    vim.notify("Nuntio: this is a load scenario block; run it with :Nuntio load.", vim.log.levels.INFO)
    return
  end

  local target_block = Document.get_block_at_line(blocks, lnum)
  if not target_block then
    if shared_block and lnum >= shared_block.start_line and lnum <= shared_block.end_line then
      vim.notify("Nuntio: '### Shared' is a configuration block; its headers and variables apply to all requests in this file.", vim.log.levels.INFO)
      return
    end
    vim.notify("Nuntio: no request found at cursor.", vim.log.levels.WARN)
    return
  end

  Runner.run_block(target_block, doc_vars, bufnr, buffer_dir, shared_block, nil, blocks)
end

--- Run all requests in current buffer sequentially
function M.run_all()
  local bufnr = vim.api.nvim_get_current_buf()
  local buffer_dir = vim.fn.expand("%:p:h")
  if not buffer_dir or buffer_dir == "" then buffer_dir = vim.uv.cwd() end

  local blocks, doc_vars, shared_block = parse_current(bufnr)
  if #blocks == 0 then
    vim.notify("Nuntio: no requests found in buffer.", vim.log.levels.WARN)
    return
  end

  Runner.run_queue(blocks, doc_vars, bufnr, buffer_dir, shared_block, function()
    vim.notify("Nuntio: finished running all requests.", vim.log.levels.INFO)
  end)
end

--- Replay last executed request
function M.replay()
  local last = Store.last_request
  if not last then
    vim.notify("Nuntio: no previous request to replay.", vim.log.levels.WARN)
    return
  end

  if not last.bufnr or not vim.api.nvim_buf_is_valid(last.bufnr) then
    vim.notify("Nuntio: the source buffer for this request is no longer available to replay.", vim.log.levels.WARN)
    return
  end

  local blocks, doc_vars, shared_block = parse_current(last.bufnr)
  local request_line = last.block.start_line or 1
  local current_block
  for _, block in ipairs(blocks) do
    if request_line >= block.start_line and request_line <= block.end_line then
      current_block = block
      break
    end
  end
  if not current_block then
    vim.notify("Nuntio: the original request no longer exists at its source location.", vim.log.levels.WARN)
    return
  end

  local buffer_dir = vim.fn.fnamemodify(vim.api.nvim_buf_get_name(last.bufnr), ":p:h")
  if not buffer_dir or buffer_dir == "" then buffer_dir = vim.uv.cwd() end
  Runner.run_block(current_block, doc_vars, last.bufnr, buffer_dir, shared_block, nil, blocks)
end

--- Open the selected response window without executing any HTTP request
---@param opts? { focus?: boolean }
function M.open(opts)
  return View.open(opts)
end

--- Close the response window without losing state
function M.close()
  View.close()
end

--- Toggle response window visibility without losing state
function M.toggle()
  View.toggle()
end

--- Focus the response window, opening it if closed
function M.focus()
  return View.focus()
end

--- Show the latest response associated with the request under cursor (no HTTP execution)
function M.response()
  return View.show_request_response()
end

--- Show the latest executed response (no HTTP execution)
function M.last()
  return View.show_last()
end

--- Select or switch the active response view tab
---@param name? string
function M.view(name)
  View.set_view(name)
end

--- Display contextual help for the current buffer
---@param context? "response"|"load"|"http"
function M.help(context)
  require("nuntio.ui.help").open(context)
end

--- Deprecated compatibility alias: opens latest if closed, toggles body/headers if open.
--- Prefer `:Nuntio toggle` and `:Nuntio view`.
function M.toggle_view()
  View.toggle_view()
end

--- Inspect / preview resolved request at cursor
function M.inspect()
  local bufnr = vim.api.nvim_get_current_buf()
  local buffer_dir = vim.fn.expand("%:p:h")
  if not buffer_dir or buffer_dir == "" then buffer_dir = vim.uv.cwd() end

  local lnum = vim.api.nvim_win_get_cursor(0)[1]
  local blocks, doc_vars, shared_block = parse_current(bufnr)
  local block = Document.get_block_at_line(blocks, lnum)
  if not block then
    vim.notify("Nuntio: no request found at cursor.", vim.log.levels.WARN)
    return
  end

  local resolved = Request.resolve(block, doc_vars, buffer_dir, bufnr, shared_block)

  local lines = {}
  table.insert(lines, "Resolved Request Preview")
  table.insert(lines, "")
  if Grpc.is_grpc(resolved) then
    table.insert(lines, string.format("GRPC %s", resolved.url))
    if resolved.grpc_target then
      table.insert(lines, string.format("# Authority: %s (%s)", resolved.grpc_target.authority, resolved.grpc_target.security))
      table.insert(lines, string.format("# Service:   %s", resolved.grpc_target.service))
      table.insert(lines, string.format("# Method:    %s", resolved.grpc_target.method))
    end
    if resolved.grpc_schema then
      for _, p in ipairs(resolved.grpc_schema.proto_files or {}) do
        table.insert(lines, string.format("# Proto:     %s", p))
      end
      for _, p in ipairs(resolved.grpc_schema.import_paths or {}) do
        table.insert(lines, string.format("# Import:    %s", p))
      end
      for _, p in ipairs(resolved.grpc_schema.protoset_files or {}) do
        table.insert(lines, string.format("# Protoset:  %s", p))
      end
    end
    for _, entry in ipairs(resolved.metadata_entries or {}) do
      local safe_val = Sensitive.redact_metadata_value(entry.name, entry.value, resolved.secret_values)
      table.insert(lines, string.format("%s: %s", entry.name, safe_val))
    end
    if resolved.body and resolved.body ~= "" then
      table.insert(lines, "")
      for _, l in ipairs(Utils.split_lines(resolved.body)) do
        table.insert(lines, l)
      end
    end
    table.insert(lines, "")
    table.insert(lines, "# Copy as curl is not available for gRPC requests.")
  else
    local curl_str = CurlImport.to_curl_string(resolved)
    table.insert(lines, string.format("%s %s %s", resolved.method, resolved.url, resolved.http_version or "HTTP/1.1"))
    for k, v in pairs(resolved.headers) do
      table.insert(lines, string.format("%s: %s", k, v))
    end
    if resolved.body and resolved.body ~= "" then
      table.insert(lines, "")
      for _, l in ipairs(Utils.split_lines(resolved.body)) do
        table.insert(lines, l)
      end
    end
    table.insert(lines, "")
    table.insert(lines, "Equivalent cURL Command")
    table.insert(lines, "")
    table.insert(lines, curl_str)
  end

  local float_buf = vim.api.nvim_create_buf(false, true)
  vim.b[float_buf].nuntio_buffer_kind = "inspect"
  vim.api.nvim_buf_set_lines(float_buf, 0, -1, false, lines)
  vim.api.nvim_set_option_value("filetype", "http", { buf = float_buf })
  vim.api.nvim_set_option_value("modifiable", false, { buf = float_buf })

  local width = math.min(100, math.floor(vim.o.columns * 0.8))
  local height = math.min(#lines + 2, math.floor(vim.o.lines * 0.8))
  local win = vim.api.nvim_open_win(float_buf, true, {
    relative = "editor",
    width = width,
    height = height,
    row = math.floor((vim.o.lines - height) / 2),
    col = math.floor((vim.o.columns - width) / 2),
    border = "rounded",
    title = " Request Inspection ",
    title_pos = "center",
  })
  vim.keymap.set("n", "q", function() pcall(vim.api.nvim_win_close, win, true) end, { buffer = float_buf, silent = true, desc = "Nuntio: Close preview" })
  vim.keymap.set("n", "<Esc>", function() pcall(vim.api.nvim_win_close, win, true) end, { buffer = float_buf, silent = true, desc = "Nuntio: Close preview" })
end

--- Copy request at cursor as curl command
function M.copy_as_curl()
  local bufnr = vim.api.nvim_get_current_buf()
  local buffer_dir = vim.fn.expand("%:p:h")
  if not buffer_dir or buffer_dir == "" then buffer_dir = vim.uv.cwd() end

  local lnum = vim.api.nvim_win_get_cursor(0)[1]
  local blocks, doc_vars, shared_block = parse_current(bufnr)
  local block = Document.get_block_at_line(blocks, lnum)
  if not block then
    vim.notify("Nuntio: no request found at cursor.", vim.log.levels.WARN)
    return
  end

  if Grpc.is_grpc(block) then
    vim.notify("Copy as curl is not available for gRPC requests.", vim.log.levels.WARN)
    return
  end

  local resolved = Request.resolve(block, doc_vars, buffer_dir, bufnr, shared_block)
  local curl_str = CurlImport.to_curl_string(resolved)
  vim.fn.setreg("+", curl_str)
  vim.fn.setreg('"', curl_str)
  vim.notify("Nuntio: copied request as cURL command.", vim.log.levels.INFO)
end

--- Load test the request at cursor
--- Arguments override `# @load`: requests=N concurrency=C duration=30s timeout=5000
---@param ... string
function M.load(...)
  local bufnr = vim.api.nvim_get_current_buf()
  local buffer_dir = vim.fn.expand("%:p:h")
  if not buffer_dir or buffer_dir == "" then buffer_dir = vim.uv.cwd() end

  local lnum = vim.api.nvim_win_get_cursor(0)[1]
  local blocks, doc_vars, shared_block, plans = parse_current(bufnr)
  local block = plan_at_line(plans, lnum) or Document.get_block_at_line(blocks, lnum)
  if not block then
    vim.notify("Nuntio: no request found at cursor.", vim.log.levels.WARN)
    return
  end

  require("nuntio.ui.load_view").start({
    block = block,
    blocks = blocks,
    plans = plans,
    doc_vars = doc_vars,
    bufnr = bufnr,
    buffer_dir = buffer_dir,
    shared_block = shared_block,
    args = { ... },
  })
end

--- Cancel a running load test (keeps partial results), or in-flight requests
function M.cancel()
  if require("nuntio.load").cancel() then
    return
  end
  require("nuntio.transport").cancel_all()
  vim.notify("Nuntio: cancelled in-flight requests.", vim.log.levels.INFO)
end

--- Convert clipboard or input curl command into .http and insert at cursor
function M.from_curl()
  local clipboard = vim.fn.getreg("+")
  local input = nil
  if clipboard and clipboard:match("^curl%s") then
    input = clipboard
  else
    input = vim.fn.input("Paste cURL command: ")
  end

  if not input or input == "" then return end
  local http_text = CurlImport.to_http(input)
  if http_text == "" then
    vim.notify("Nuntio: could not parse curl command.", vim.log.levels.ERROR)
    return
  end

  local lines = Utils.split_lines(http_text)
  local row = vim.api.nvim_win_get_cursor(0)[1]
  vim.api.nvim_buf_set_lines(0, row, row, false, lines)
  vim.notify("Nuntio: inserted HTTP request from cURL.", vim.log.levels.INFO)
end

--- Select environment
function M.select_env()
  Pickers.select_env()
end

--- Find and jump to request block (Fuzzy Request Picker)
---@param scope_or_opts? string|table "buffer"|"workspace" or configuration options
function M.find_request(scope_or_opts)
  Pickers.find(scope_or_opts)
end

M.find = M.find_request

--- Jump to next request block
function M.jump_next()
  local blocks, _ = parse_current()
  local cur_line = vim.api.nvim_win_get_cursor(0)[1]
  for _, b in ipairs(blocks) do
    if b.start_line > cur_line then
      vim.api.nvim_win_set_cursor(0, { b.start_line, 0 })
      return
    end
  end
  vim.notify("Nuntio: no next request.", vim.log.levels.INFO)
end

--- Jump to previous request block
function M.jump_prev()
  local blocks, _ = parse_current()
  local cur_line = vim.api.nvim_win_get_cursor(0)[1]
  local prev = nil
  for _, b in ipairs(blocks) do
    if b.start_line < cur_line then
      prev = b
    else
      break
    end
  end
  if prev then
    vim.api.nvim_win_set_cursor(0, { prev.start_line, 0 })
  else
    vim.notify("Nuntio: no previous request.", vim.log.levels.INFO)
  end
end

--- Open scratchpad
function M.scratchpad()
  local buf = vim.api.nvim_create_buf(true, false)
  vim.api.nvim_set_option_value("filetype", "http", { buf = buf })
  local template = {
    "@baseUrl = https://httpbin.org",
    "",
    "### 1. Get JSON sample",
    "# @name sample_get",
    "GET {{baseUrl}}/json",
    "Accept: application/json",
    "",
    "### 2. Post data referencing previous response",
    "# @env-json-key author = $.slideshow.author",
    "POST {{baseUrl}}/post",
    "Content-Type: application/json",
    "",
    "{",
    '  "message": "Hello from nuntio.nvim!",',
    '  "timestamp": "{{$isoTimestamp}}",',
    '  "uuid": "{{$uuid}}"',
    "}",
  }
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, template)
  vim.api.nvim_set_current_buf(buf)
end

--- Inspect or manage cookies in cookie jar
function M.cookies()
  local CookiesUI = require("nuntio.ui.cookies")
  CookiesUI.open()
end

--- Get currently active environment for buffer (useful for statuslines)
---@param bufnr? integer
---@return string
function M.get_selected_env(bufnr)
  return Env.get_current_env(bufnr or vim.api.nvim_get_current_buf())
end

--- Open interactive history picker ("all" default, or "request")
---@param scope? string
function M.history(scope)
  local History = require("nuntio.ui.history")
  History.open(scope)
end

--- Diff selected response against previous
function M.diff()
  local History = require("nuntio.ui.history")
  History.diff_previous()
end

M.history_diff = M.diff

--- Clear response history and reset selection
function M.clear_history()
  Store.clear_history()
  vim.notify("Nuntio: cleared response history.", vim.log.levels.INFO)
end

--- Open interactive Live Filter (JQ / JSONPath) for active response
function M.filter()
  require("nuntio.ui.filter").open()
end

--- Clear active response filter
function M.filter_clear()
  require("nuntio.ui.filter").clear()
end

--- Format current .http document
---@param bufnr? integer
function M.format(bufnr)
  bufnr = bufnr or vim.api.nvim_get_current_buf()
  local Formatter = require("nuntio.lsp.formatter")
  local edits = Formatter.format_document(bufnr)
  if edits and #edits > 0 then
    local new_lines = vim.split(edits[1].newText, "\n")
    if #new_lines > 0 and new_lines[#new_lines] == "" then
      table.remove(new_lines, #new_lines)
    end
    vim.api.nvim_buf_set_lines(bufnr, 0, -1, false, new_lines)
    vim.notify("nuntio: formatted document", vim.log.levels.INFO)
  end
end

--- Restart in-process LSP server
function M.lsp_restart()
  require("nuntio.lsp").restart()
end

--- Browse OpenAPI endpoints grouped by tag and insert or run generated requests
---@param source? string Optional OpenAPI file path or URL
function M.endpoints(source)
  require("nuntio.ui.endpoints").open(source)
end

--- Load, reload, inspect, authenticate, trust, or clear active OpenAPI specification
---@param ... string File path, URL, "status", "reload", "clear", "auth [url]", or "trust [url]"
function M.openapi(...)
  require("nuntio.openapi").command(...)
end

--- Introspect, trust, clear, or check status of gRPC LSP reflection/local schemas
---@param ... string "introspect" | "trust" | "clear" | "status"
function M.grpc(...)
  require("nuntio.lsp.grpc_completion").command(...)
end

--- Open contextual JSON Explorer actions at cursor (or tree explorer outside JSON body)
function M.explore()
  require("nuntio.ui.json_explorer").open_actions()
end

--- Open interactive collapsible JSON Tree Explorer for the selected response
function M.json_tree()
  require("nuntio.ui.json_explorer").open_tree()
end

--- Copy the JSONPath under cursor in the response window
function M.json_path()
  require("nuntio.ui.json_explorer").copy_path_at_cursor()
end

--- Open interactive `# @assert` generator for the selected or cursor request's response
function M.generate_tests()
  require("nuntio.ui.test_gen_view").open()
end

return M
