local Config = require("nuntio.config")
local Curl = require("nuntio.transport.curl")
local Dividers = require("nuntio.ui.dividers")
local Document = require("nuntio.parser.document")
local Filter = require("nuntio.ui.filter")
local Format = require("nuntio.ui.format")
local Help = require("nuntio.ui.help")
local Highlights = require("nuntio.ui.highlights")
local History = require("nuntio.ui.history")
local Inlay = require("nuntio.ui.inlay")
local Keymaps = require("nuntio.ui.keymaps")
local Nuntio = require("nuntio")
local RequestId = require("nuntio.request_id")
local Session = require("nuntio.ui.session")
local Store = require("nuntio.store")
local View = require("nuntio.ui.view")
local Winbar = require("nuntio.ui.winbar")

--- Helper to reset UI/store state cleanly between tests
local function reset_all()
  View.close()
  Help.close()
  if Session.state.bufnr and vim.api.nvim_buf_is_valid(Session.state.bufnr) then
    pcall(vim.api.nvim_buf_delete, Session.state.bufnr, { force = true })
  end
  Session.state.bufnr = nil
  Session.state.winid = nil
  Session.state.origin_winid = nil
  Session.state.panel_mode = nil
  Session.state.active_view = nil
  Store.clear_history()
  Session.reset()
  Config.setup({})
end

--- Helper to create a stored response with realistic fields
local function make_resp(overrides)
  local base = {
    id = Store.next_id(),
    name = "sample_req",
    method = "GET",
    url = "https://api.example.com/items/1",
    status = 200,
    status_text = "OK",
    headers = { ["content-type"] = "application/json", ["x-req-id"] = "r1" },
    raw_headers = "HTTP/1.1 200 OK\nContent-Type: application/json\nX-Req-Id: r1\n",
    cookies = {},
    body = '{"id": 1, "name": "alpha"}',
    raw_body = '{"id": 1, "name": "alpha"}',
    json = { id = 1, name = "alpha" },
    time = 42,
    stats = { time_total = 0.042, size_download = 26 },
    verbose = "* Connected to api.example.com\n< HTTP/1.1 200 OK\n",
    timestamp = os.time(),
    env = "dev",
    request_snapshot = {
      method = "GET",
      url = "https://api.example.com/items/1",
      headers = { ["Accept"] = "application/json" },
      body = "",
    },
  }
  for k, v in pairs(overrides or {}) do
    base[k] = v
  end
  return base
end

--- Helper to capture vim.notify calls during a function
local function capture_notify(fn)
  local orig = vim.notify
  local msgs = {}
  vim.notify = function(msg, level)
    table.insert(msgs, { msg = tostring(msg), level = level })
  end
  local ok, err = pcall(fn)
  vim.notify = orig
  if not ok then error(err) end
  return msgs
end

describe("UI Overhaul: Response Lifecycle & Window Management", function()
  it("separates visualization from execution: open, close, reopen, toggle, focus never call Curl", function()
    reset_all()
    local curl_calls = 0
    local orig_exec = Curl.execute
    Curl.execute = function(...)
      curl_calls = curl_calls + 1
      return orig_exec(...)
    end

    local editor_win = vim.api.nvim_get_current_win()
    local r1 = make_resp({ name = "create_order", method = "POST", url = "https://api.example.com/orders", status = 201, status_text = "Created", body = '{"order": 101}' })
    Store.add_response(r1, r1.request_snapshot)

    -- Opening displays r1 and preserves editor focus by default
    assert_true(View.open(), "View.open succeeds")
    assert_true(Session.is_showing_response(true), "response window is open")
    assert_eq(vim.api.nvim_get_current_win(), editor_win, "editor focus preserved when focus_on_open = false")

    -- Switch to headers tab, then close
    View.switch_view("headers")
    assert_eq(View.active_view, "headers")
    View.close()
    assert_true(not Session.is_window_open(true), "response window closed")

    -- Reopen: must preserve selected response AND active tab without calling curl
    assert_true(View.open(), "reopen succeeds")
    assert_eq(Session.get_selected().id, r1.id, "selected response preserved across close/reopen")
    assert_eq(View.active_view, "headers", "active tab preserved across close/reopen")

    -- Toggle repeatedly
    View.toggle()
    assert_true(not Session.is_window_open(true), "toggle closes open window")
    View.toggle()
    assert_true(Session.is_showing_response(true), "toggle reopens window")
    assert_eq(View.active_view, "headers", "toggle preserves active tab")

    -- Focus moves cursor to response window; closing restores origin editor window
    assert_true(View.focus(), "focus succeeds")
    assert_eq(vim.api.nvim_get_current_win(), View.winid, "cursor is in response window")
    View.close()
    assert_eq(vim.api.nvim_get_current_win(), editor_win, "closing restored originating editor window")

    -- Focus when closed opens and focuses
    assert_true(View.focus(), "focus opens when closed")
    assert_eq(vim.api.nvim_get_current_win(), View.winid, "cursor focused in reopened window")

    assert_eq(curl_calls, 0, "no HTTP execution triggered by any visualization command")
    Curl.execute = orig_exec
    reset_all()
  end)

  it("handles empty states with concise actionable feedback", function()
    reset_all()
    local msgs_open = capture_notify(function() assert_true(not View.open()) end)
    assert_true(#msgs_open > 0 and msgs_open[1].msg:find("no responses available", 1, true) ~= nil)

    local msgs_last = capture_notify(function() assert_true(not View.show_last()) end)
    assert_true(#msgs_last > 0 and msgs_last[1].msg:find("no responses available", 1, true) ~= nil)

    local msgs_hist = capture_notify(function() History.open() end)
    assert_true(#msgs_hist > 0 and msgs_hist[1].msg:find("response history is empty", 1, true) ~= nil)

    reset_all()
  end)

  it("recovers cleanly from manually closed windows and deleted response buffers", function()
    reset_all()
    local r1 = make_resp({ body = '{"ok": true}' })
    Store.add_response(r1)
    View.open()
    local win = View.winid
    local buf = View.bufnr
    assert_not_nil(win)
    assert_not_nil(buf)

    -- User closes window with native Neovim API
    vim.api.nvim_win_close(win, true)
    assert_true(not Session.is_window_open(true), "stale winid cleaned up")
    assert_eq(Session.get_selected().id, r1.id, "selection survives manual close")

    -- User deletes buffer manually
    vim.api.nvim_buf_delete(buf, { force = true })
    assert_nil(Session.state.bufnr, "stale bufnr cleared on BufDelete")

    -- Reopening recreates buffer and renders r1 cleanly
    assert_true(View.open(), "reopen recovers after buffer deletion")
    assert_true(vim.api.nvim_buf_is_valid(View.bufnr), "new valid buffer created")
    local lines = vim.api.nvim_buf_get_lines(View.bufnr, 0, -1, false)
    assert_true(table.concat(lines, "\n"):find('"ok": true', 1, true) ~= nil, "body re-rendered cleanly")
    reset_all()
  end)

  it("respects user closing response panel while a request is in flight", function()
    reset_all()
    local r1 = make_resp({ body = '{"first": 1}' })
    local r2 = make_resp({ body = '{"second": 2}' })
    Store.add_response(r1)
    View.open()

    -- Simulate request started, then user closes panel before completion
    Session.on_request_started()
    View.close()
    assert_true(Session.state.dismissed_while_running, "dismissal recorded while in flight")

    -- Response arrives: selection updates, but panel stays closed
    Store.add_response(r2)
    Session.on_request_finished()
    View.on_response_received(r2)
    assert_true(not Session.is_window_open(true), "panel not forced open after user dismissed it")
    assert_eq(Session.get_selected().id, r2.id, "selected response still updated to r2")

    -- Explicit open shows r2 immediately
    View.open()
    assert_true(Session.is_showing_response(true))
    local text = table.concat(vim.api.nvim_buf_get_lines(View.bufnr, 0, -1, false), "\n")
    assert_true(text:find('"second": 2', 1, true) ~= nil)
    reset_all()
  end)

  it("keeps load report from corrupting response selection and active view", function()
    reset_all()
    local r1 = make_resp({ name = "my_api", body = '{"data": 42}' })
    Store.add_response(r1)
    View.select_response(r1, { open = true })
    View.switch_view("stats")
    assert_eq(View.active_view, "stats")

    -- Show a load report buffer in the shared panel window
    local load_buf = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_buf_set_lines(load_buf, 0, -1, false, { "Load Test Report" })
    View.show_buffer(load_buf, " Load Test ")
    assert_eq(Session.state.panel_mode, "load")
    assert_eq(Session.get_selected().id, r1.id, "load report does not overwrite selected response")
    assert_eq(View.active_view, "stats", "load report does not overwrite active view")

    -- Opening response restores response buffer & stats view
    View.open()
    assert_eq(Session.state.panel_mode, "response")
    assert_eq(vim.api.nvim_win_get_buf(View.winid), View.bufnr)
    assert_eq(View.active_view, "stats")

    pcall(vim.api.nvim_buf_delete, load_buf, { force = true })
    reset_all()
  end)

  it("handles empty bodies, HEAD, 204, binary, invalid JSON, and large payload truncation safely", function()
    reset_all()
    -- 1. HEAD / 204 keeps active_view = "body" instead of mutating user's tab
    local r_204 = make_resp({ method = "DELETE", status = 204, status_text = "No Content", body = "", raw_body = "" })
    Store.add_response(r_204)
    View.active_view = "body"
    View.display(r_204)
    assert_eq(View.active_view, "body", "204 does not mutate active_view")
    local t_204 = table.concat(vim.api.nvim_buf_get_lines(View.bufnr, 0, -1, false), "\n")
    assert_true(t_204:find("No response body", 1, true) ~= nil)

    -- 2. Binary body renders clean notice instead of crashing on NUL bytes
    local r_bin = make_resp({
      headers = { ["content-type"] = "image/png" },
      body = "\137PNG\r\n\26\n\0\0\0\rIHDR",
      raw_body = "\137PNG\r\n\26\n\0\0\0\rIHDR",
    })
    Store.add_response(r_bin)
    View.display(r_bin)
    local t_bin = table.concat(vim.api.nvim_buf_get_lines(View.bufnr, 0, -1, false), "\n")
    assert_true(t_bin:find("Binary response", 1, true) ~= nil)

    -- 3. Invalid JSON falls back cleanly
    local r_badjson = make_resp({
      headers = { ["content-type"] = "application/json" },
      body = "{not valid json",
      raw_body = "{not valid json",
    })
    Store.add_response(r_badjson)
    View.display(r_badjson)
    assert_eq(vim.api.nvim_buf_get_lines(View.bufnr, 0, 1, false)[1], "{not valid json")

    -- 4. Large body truncated according to ui.response.max_size
    Config.setup({ ui = { response = { max_size = 64 } } })
    local huge = string.rep("A", 200)
    local r_large = make_resp({ headers = { ["content-type"] = "text/plain" }, body = huge, raw_body = huge })
    Store.add_response(r_large)
    View.display(r_large)
    local displayed = table.concat(vim.api.nvim_buf_get_lines(View.bufnr, 0, -1, false), "\n")
    assert_eq(#displayed, 64, "body truncated to max_size")
    -- Copy body still preserves full raw payload
    View.copy_body()
    assert_eq(vim.fn.getreg('"'), huge, "full raw body preserved for copy")
    reset_all()
  end)
end)

describe("UI Overhaul: History Selection Consistency & Request Identity", function()
  it("keeps all views, copy actions, and filters locked to a selected historical response", function()
    reset_all()
    local r1 = make_resp({
      name = "first_req",
      method = "POST",
      url = "https://api.example.com/v1/first",
      status = 201,
      status_text = "Created",
      headers = { ["content-type"] = "application/json", ["x-which"] = "FIRST" },
      raw_headers = "HTTP/1.1 201 Created\nX-Which: FIRST\n",
      body = '{"item": "from_first", "count": 1}',
      raw_body = '{"item": "from_first", "count": 1}',
      time = 111,
      verbose = "* FIRST_TRACE",
      request_snapshot = {
        method = "POST",
        url = "https://api.example.com/v1/first",
        headers = { ["X-Sent"] = "sent_first" },
        body = '{"sent": "first_payload"}',
      },
    })
    local r2 = make_resp({
      name = "second_req",
      method = "GET",
      url = "https://api.example.com/v1/second",
      status = 200,
      status_text = "OK",
      headers = { ["content-type"] = "application/json", ["x-which"] = "SECOND" },
      raw_headers = "HTTP/1.1 200 OK\nX-Which: SECOND\n",
      body = '{"item": "from_second", "count": 2}',
      raw_body = '{"item": "from_second", "count": 2}',
      time = 222,
      verbose = "* SECOND_TRACE",
      request_snapshot = {
        method = "GET",
        url = "https://api.example.com/v1/second",
        headers = { ["X-Sent"] = "sent_second" },
        body = "",
      },
    })

    Store.add_response(r1, r1.request_snapshot)
    Store.add_response(r2, r2.request_snapshot)

    -- Display latest, then explicitly select the older historical response r1
    View.display(r2)
    assert_eq(View.history_idx, 2)

    View.select_response(r1, { open = true })
    assert_eq(View.history_idx, 1, "history_idx stays on r1 (not reset to #Store.history)")
    assert_eq(Session.get_selected().id, r1.id)

    -- Body view shows r1
    View.switch_view("body")
    local body_txt = table.concat(vim.api.nvim_buf_get_lines(View.bufnr, 0, -1, false), "\n")
    assert_true(body_txt:find("from_first", 1, true) ~= nil, "body belongs to r1")

    -- Headers view shows r1
    View.switch_view("headers")
    local hdr_txt = table.concat(vim.api.nvim_buf_get_lines(View.bufnr, 0, -1, false), "\n")
    assert_true(hdr_txt:find("X-Which: FIRST", 1, true) ~= nil, "headers belong to r1")

    -- Stats view shows r1
    View.switch_view("stats")
    local stats_txt = table.concat(vim.api.nvim_buf_get_lines(View.bufnr, 0, -1, false), "\n")
    assert_true(stats_txt:find("111ms", 1, true) ~= nil, "stats belong to r1")
    assert_true(stats_txt:find("/v1/first", 1, true) ~= nil, "stats URL belongs to r1")

    -- Raw view shows r1
    View.switch_view("verbose")
    local raw_txt = table.concat(vim.api.nvim_buf_get_lines(View.bufnr, 0, -1, false), "\n")
    assert_true(raw_txt:find("FIRST_TRACE", 1, true) ~= nil, "raw trace belongs to r1")

    -- Copy as cURL copies r1's SENT request snapshot (not r2, and not response headers/body)
    View.copy_as_curl()
    local copied_curl = vim.fn.getreg('"')
    assert_true(copied_curl:find("/v1/first", 1, true) ~= nil, "curl URL from r1")
    assert_true(copied_curl:find("sent_first", 1, true) ~= nil, "curl header from sent request")
    assert_true(copied_curl:find("first_payload", 1, true) ~= nil, "curl body from sent request")
    assert_true(copied_curl:find("X-Which", 1, true) == nil, "does not include response headers in curl")

    -- Filter applies ONLY to r1, not r2
    View.switch_view("body")
    Filter.active_filter = "$.item"
    View.refresh(true)
    assert_eq(vim.api.nvim_buf_get_lines(View.bufnr, 0, 1, false)[1], "from_first")
    View.copy_body()
    assert_eq(vim.fn.getreg('"'), "from_first", "copy_body respects active filter on selected response")

    -- Navigate forward to r2: r2 must NOT inherit r1's filter
    View.nav_history(1)
    assert_eq(Session.get_selected().id, r2.id)
    assert_nil(Filter.active_filter, "filter does not leak onto r2")
    local r2_body = table.concat(vim.api.nvim_buf_get_lines(View.bufnr, 0, -1, false), "\n")
    assert_true(r2_body:find("from_second", 1, true) ~= nil)

    -- Navigate back to r1: r1's filter is still remembered
    View.nav_history(-1)
    assert_eq(Session.get_selected().id, r1.id)
    assert_eq(Filter.active_filter, "$.item", "r1 retains its own filter")
    reset_all()
  end)

  it("associates responses with originating requests accurately across edits, shared URLs, and multiple files", function()
    reset_all()
    local curl_calls = 0
    local orig_exec = Curl.execute
    Curl.execute = function(...)
      curl_calls = curl_calls + 1
      return orig_exec(...)
    end

    -- Create two distinct HTTP buffers
    local buf_a = vim.api.nvim_create_buf(true, false)
    vim.bo[buf_a].filetype = "http"
    pcall(vim.api.nvim_buf_set_name, buf_a, "/tmp/nuntio_ident_a.http")
    vim.api.nvim_buf_set_lines(buf_a, 0, -1, false, {
      "### Admin Search",
      "POST https://api.example.com/search",
      "X-Role: admin",
      "",
      '{"q": "admin"}',
      "",
      "### Guest Search",
      "POST https://api.example.com/search",
      "X-Role: guest",
      "",
      '{"q": "guest"}',
      "",
      "###",
      "GET https://api.example.com/anon",
    })

    local buf_b = vim.api.nvim_create_buf(true, false)
    vim.bo[buf_b].filetype = "http"
    pcall(vim.api.nvim_buf_set_name, buf_b, "/tmp/nuntio_ident_b.http")
    vim.api.nvim_buf_set_lines(buf_b, 0, -1, false, {
      "GET https://api.example.com/anon",
    })

    local blocks_a = Document.parse_document(vim.api.nvim_buf_get_lines(buf_a, 0, -1, false))
    local blocks_b = Document.parse_document(vim.api.nvim_buf_get_lines(buf_b, 0, -1, false))

    -- Record stored responses for each request
    local resp_admin = make_resp({
      name = blocks_a[1].name,
      method = "POST",
      url = "https://api.example.com/search",
      body = '{"who": "admin"}',
      request_ref = RequestId.from_block(blocks_a[1], buf_a, blocks_a),
    })
    local resp_guest = make_resp({
      name = blocks_a[2].name,
      method = "POST",
      url = "https://api.example.com/search",
      body = '{"who": "guest"}',
      request_ref = RequestId.from_block(blocks_a[2], buf_a, blocks_a),
    })
    local resp_anon_a = make_resp({
      name = nil,
      method = "GET",
      url = "https://api.example.com/anon",
      body = '{"file": "A"}',
      request_ref = RequestId.from_block(blocks_a[3], buf_a, blocks_a),
    })
    local resp_anon_b = make_resp({
      name = nil,
      method = "GET",
      url = "https://api.example.com/anon",
      body = '{"file": "B"}',
      request_ref = RequestId.from_block(blocks_b[1], buf_b, blocks_b),
    })

    Store.add_response(resp_admin)
    Store.add_response(resp_guest)
    Store.add_response(resp_anon_a)
    Store.add_response(resp_anon_b)

    -- 1. Requests with identical URL but different headers/body stay distinct
    vim.api.nvim_set_current_buf(buf_a)
    assert_true(View.show_request_response(buf_a, 2))
    assert_eq(Session.get_selected().id, resp_admin.id, "matched Admin Search")

    assert_true(View.show_request_response(buf_a, 8))
    assert_eq(Session.get_selected().id, resp_guest.id, "matched Guest Search despite identical URL")

    -- 2. Anonymous requests in different files stay isolated
    assert_true(View.show_request_response(buf_a, 14))
    assert_eq(Session.get_selected().id, resp_anon_a.id, "matched anonymous request in file A")

    vim.api.nvim_set_current_buf(buf_b)
    assert_true(View.show_request_response(buf_b, 1))
    assert_eq(Session.get_selected().id, resp_anon_b.id, "matched anonymous request in file B")

    -- 3. Survives inserting lines above a request (document modification)
    vim.api.nvim_buf_set_lines(buf_a, 0, 0, false, { "# inserted comment 1", "# inserted comment 2", "" })
    assert_true(View.show_request_response(buf_a, 5)) -- Admin Search shifted down by 3 lines
    assert_eq(Session.get_selected().id, resp_admin.id, "matched Admin Search after line insertion")

    -- 4. Request-scoped history isolates entries
    local blocks_a_shifted = Document.parse_document(vim.api.nvim_buf_get_lines(buf_a, 0, -1, false))
    local admin_ref = RequestId.from_block(blocks_a_shifted[1], buf_a, blocks_a_shifted)
    local admin_hist = Store.get_history_for_request(admin_ref)
    assert_eq(#admin_hist, 1)
    assert_eq(admin_hist[1].id, resp_admin.id)

    -- 5. Unexecuted request reports clearly
    vim.api.nvim_buf_set_lines(buf_a, -1, -1, false, { "", "### Never Run", "GET https://api.example.com/never" })
    local line_count = vim.api.nvim_buf_line_count(buf_a)
    local msgs = capture_notify(function()
      assert_true(not View.show_request_response(buf_a, line_count))
    end)
    assert_true(msgs[1].msg:find("has not been executed", 1, true) ~= nil)

    assert_eq(curl_calls, 0, "request-response lookup never executes HTTP")

    Curl.execute = orig_exec
    pcall(vim.api.nvim_buf_delete, buf_a, { force = true })
    pcall(vim.api.nvim_buf_delete, buf_b, { force = true })
    reset_all()
  end)

  it("flags ambiguous duplicate names rather than silently guessing", function()
    reset_all()
    local buf = vim.api.nvim_create_buf(false, true)
    vim.bo[buf].filetype = "http"
    vim.api.nvim_buf_set_lines(buf, 0, -1, false, {
      "### First",
      "# @name dup_req",
      "GET https://api.example.com/one",
      "",
      "### Second",
      "# @name dup_req",
      "GET https://api.example.com/two",
    })
    local blocks = Document.parse_document(vim.api.nvim_buf_get_lines(buf, 0, -1, false))
    local r1 = make_resp({ name = "dup_req", request_ref = RequestId.from_block(blocks[1], buf, blocks) })
    local r2 = make_resp({ name = "dup_req", request_ref = RequestId.from_block(blocks[2], buf, blocks) })
    Store.add_response(r1)
    Store.add_response(r2)

    -- Now modify block 2's URL AND shift its line so neither fingerprint nor line overlap matches uniquely
    vim.api.nvim_buf_set_lines(buf, 0, -1, false, {
      "### First",
      "# @name dup_req",
      "GET https://api.example.com/one",
      "",
      "",
      "",
      "",
      "",
      "### Second",
      "# @name dup_req",
      "GET https://api.example.com/two-edited",
    })
    local edited = Document.parse_document(vim.api.nvim_buf_get_lines(buf, 0, -1, false))
    local target_ref = RequestId.from_block(edited[2], buf, edited)
    local found, meta = Store.find_response_for_request(target_ref, edited)
    assert_nil(found, "ambiguous duplicate name must not silently return a response")
    assert_eq(meta.status, "ambiguous")
    assert_true(#meta.candidates == 2, "returns both candidate responses")

    pcall(vim.api.nvim_buf_delete, buf, { force = true })
    reset_all()
  end)
end)

describe("UI Overhaul: Responsive Rendering, Metrics & Colorscheme Compatibility", function()
  it("keeps active view visible and prevents overflow across wide, compact, and narrow widths", function()
    reset_all()
    local resp = make_resp({
      name = "Very Long Multilingual Endpoint 製品詳細情報",
      method = "GET",
      url = "https://user:secretpass@api.example.com/api/v2/products/999999999?api_key=supersecret&q=test",
      status = 404,
      status_text = "Not Found",
      time = 2604,
      stats = { size_download = 36 },
      assertions = { total = 2, passed = 1, failed = 1, results = {} },
    })
    Store.add_response(resp)
    Session.select(resp)

    for _, width in ipairs({ 120, 72, 52, 38, 28, 20 }) do
      for _, active in ipairs({ "body", "headers", "tests", "stats", "verbose" }) do
        local bar = Winbar.render(active, resp, width)
        local rendered_w = Format.display_width(bar)
        assert_true(rendered_w <= width, string.format("width=%d active=%s overflowed (%d cells): %s", width, active, rendered_w, bar))
        assert_true(bar:find("NuntioWinbarActive", 1, true) ~= nil, string.format("active highlight present at width=%d active=%s", width, active))
        -- Status code remains accessible down to 20 cols
        if width >= 20 then
          assert_true(bar:find("404", 1, true) ~= nil, string.format("status 404 visible at width=%d", width))
        end
      end
    end

    -- Narrow mode shows "Label k/N" style counter for active view
    local narrow = Winbar.render("stats", resp, 26)
    assert_true(narrow:find("Stats", 1, true) ~= nil, "active tab label visible in narrow layout")
    assert_true(narrow:find("5/6", 1, true) ~= nil, "tab index counter visible in narrow layout")
    reset_all()
  end)

  it("supports plain-text icons-disabled mode and opt-in emoji/nerd icon styles", function()
    reset_all()
    Config.setup({ ui = { icons = false } })

    local resp = make_resp({
      status = 200,
      time = 45,
      assertions = { total = 2, passed = 2, failed = 0, results = { { ok = true, expr = "status == 200" } } },
    })
    local bar = Winbar.render("body", resp, 100)
    assert_true(bar:find("✔", 1, true) == nil, "no checkmark glyph when icons=false")
    assert_true(bar:find("OK 2/2", 1, true) ~= nil, "plain-text OK fallback rendered")
    assert_true(bar:find("|", 1, true) ~= nil, "ASCII separator when icons=false")

    -- Opt-in emoji mode renders tasteful emojis when wide and stays width-bounded when narrow
    Config.setup({ ui = { icons = "emoji" } })
    local emoji_wide = Winbar.render("body", resp, 120)
    assert_true(emoji_wide:find("📄 Body", 1, true) ~= nil, "emoji tab icon in wide layout")
    assert_true(emoji_wide:find("✅", 1, true) ~= nil, "emoji status/pass icon in wide layout")
    assert_true(emoji_wide:find("⏱ 45ms", 1, true) ~= nil, "emoji duration icon in wide layout")
    assert_true(Format.display_width(emoji_wide) <= 120, "emoji wide winbar fits within width")

    for _, w in ipairs({ 60, 40, 28, 20 }) do
      local emoji_narrow = Winbar.render("stats", resp, w)
      assert_true(Format.display_width(emoji_narrow) <= w, "emoji winbar fits at width=" .. w)
      assert_true(emoji_narrow:find("NuntioWinbarActive", 1, true) ~= nil, "active tab visible in emoji mode at width=" .. w)
    end

    -- Opt-in nerd mode renders Nerd Font glyphs cleanly and fits width
    Config.setup({ ui = { icons = "nerd" } })
    local nerd_wide = Winbar.render("body", resp, 120)
    assert_true(nerd_wide:find("󰖟 Body", 1, true) ~= nil, "nerd tab icon in wide layout")
    assert_true(Format.display_width(nerd_wide) <= 120, "nerd wide winbar fits within width")
    reset_all()
  end)

  it("formats durations, decimal SI byte sizes, and sanitizes URLs consistently", function()
    assert_eq(Format.format_duration(42), "42ms")
    assert_eq(Format.format_duration(850), "850ms")
    assert_eq(Format.format_duration(1240), "1.24s")
    assert_eq(Format.format_duration(2604), "2.60s")
    assert_eq(Format.format_duration(72000), "1m 12s")

    assert_eq(Format.format_bytes(36), "36 B")
    assert_eq(Format.format_bytes(1200), "1.2 KB")
    assert_eq(Format.format_bytes(245000), "245 KB")
    assert_eq(Format.format_bytes(1400000), "1.4 MB")

    -- Secret redaction in decorative URLs
    local clean = Format.sanitize_url("https://alice:hunter2@api.example.com/v1?token=abc&api_key=xyz&page=2")
    assert_true(clean:find("hunter2", 1, true) == nil, "userinfo password redacted")
    assert_true(clean:find("abc", 1, true) == nil, "token redacted")
    assert_true(clean:find("xyz", 1, true) == nil, "api_key redacted")
    assert_true(clean:find("page=2", 1, true) ~= nil, "non-secret query param kept")

    -- Display-cell truncation handles CJK wide characters without exceeding cell budget
    local cjk = Format.truncate_display("日本語の長いリクエスト名テスト", 10)
    assert_true(vim.fn.strdisplaywidth(cjk) <= 10, "CJK truncation respects display width")
  end)

  it("separates HTTP status color from assertion outcome color in inlays", function()
    reset_all()
    local buf = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_buf_set_lines(buf, 0, -1, false, { "### Expect 404", "GET https://api.example.com/missing" })

    Inlay.set_done(buf, 1, 404, 2604, { total = 1, passed = 1, failed = 0, results = {} })
    local ns = vim.api.nvim_create_namespace("nuntio_inlay")
    local marks = vim.api.nvim_buf_get_extmarks(buf, ns, 0, -1, { details = true })
    assert_eq(#marks, 1)
    local vt = marks[1][4].virt_text
    assert_eq(vt[1][1], " 404")
    assert_eq(vt[1][2], "NuntioStatus4xx", "404 keeps HTTP 4xx semantic highlight")
    assert_true(vt[2][1]:find("2.60s", 1, true) ~= nil, "uses unified duration format")
    assert_eq(vt[4][2], "NuntioAssertPass", "passing assertion uses distinct NuntioAssertPass highlight")

    pcall(vim.api.nvim_buf_delete, buf, { force = true })
    reset_all()
  end)

  it("uses semantic default highlight links and preserves user overrides", function()
    reset_all()
    vim.api.nvim_set_hl(0, "NuntioStatus2xx", { fg = "#123456", bold = true })
    Highlights.setup()
    local hl = vim.api.nvim_get_hl(0, { name = "NuntioStatus2xx", link = true })
    assert_eq(hl.fg, 0x123456, "user override preserved by default = true")
    -- Restore clean default link (simulating :colorscheme clearing highlights)
    vim.cmd("hi clear NuntioStatus2xx")
    Highlights.setup()
    local linked = vim.api.nvim_get_hl(0, { name = "NuntioStatus2xx", link = true })
    assert_eq(linked.link, "DiagnosticOk", "links to native DiagnosticOk")

    -- Verify ColorScheme event restores semantic links cleanly
    vim.cmd("hi clear NuntioStatus4xx")
    vim.api.nvim_exec_autocmds("ColorScheme", { modeline = false })
    local after_cs = vim.api.nvim_get_hl(0, { name = "NuntioStatus4xx", link = true })
    assert_eq(after_cs.link, "DiagnosticWarn", "ColorScheme autocmd restores default links")

    -- Verify Stats and Raw views apply semantic extmark highlights
    local r = make_resp({
      method = "GET",
      status = 200,
      time = 120,
      stats = { time_namelookup = 0.01, time_starttransfer = 0.08, time_total = 0.12, size_download = 429 },
      verbose = "* Connected\n> GET /items HTTP/1.1\n< HTTP/1.1 200 OK\n",
    })
    Store.add_response(r)
    View.select_response(r, { open = true })
    View.switch_view("stats")
    local content_ns = vim.api.nvim_create_namespace("nuntio_view_content")
    local stats_marks = vim.api.nvim_buf_get_extmarks(View.bufnr, content_ns, 0, -1, { details = true })
    local hls = {}
    for _, m in ipairs(stats_marks) do hls[m[4].hl_group] = true end
    assert_true(hls["NuntioResponseTitle"], "stats headings highlighted")
    assert_true(hls["NuntioHelpSection"], "stats keys highlighted")
    assert_true(hls["NuntioMethodGet"], "stats method highlighted")
    assert_true(hls["NuntioStatus2xx"], "stats status highlighted")
    assert_true(hls["Number"], "stats numeric metrics highlighted")

    View.switch_view("verbose")
    local raw_marks = vim.api.nvim_buf_get_extmarks(View.bufnr, content_ns, 0, -1, { details = true })
    local raw_hls = {}
    for _, m in ipairs(raw_marks) do raw_hls[m[4].hl_group] = true end
    assert_true(raw_hls["Comment"], "curl * lines highlighted")
    assert_true(raw_hls["DiagnosticInfo"], "curl > lines highlighted")
    assert_true(raw_hls["DiagnosticOk"], "curl < lines highlighted")
    reset_all()
  end)
end)

describe("UI Overhaul: Native Vim Keymaps, Customization & Contextual Help", function()
  local function get_buf_maps(buf)
    local map_by_lhs = {}
    for _, m in ipairs(vim.api.nvim_buf_get_keymap(buf, "n")) do
      map_by_lhs[m.lhs] = m
    end
    return map_by_lhs
  end

  it("preserves native Vim navigation and registers documented response keymaps", function()
    reset_all()
    local r1 = make_resp()
    Store.add_response(r1)
    View.open()
    local maps = get_buf_maps(View.bufnr)

    -- Native Vim keys must NOT be overridden
    for _, native_key in ipairs({ "h", "j", "k", "l", "w", "b", "e", "{", "}", "y", "v", "V", "a", "c", "s", "r", "f", "F", "t", "T", "/", "n", "N", "gx", "<Esc>" }) do
      assert_nil(maps[native_key], "native Vim key '" .. native_key .. "' must not be overridden")
    end

    -- Default response mappings exist and carry which-key descriptions
    for _, key in ipairs({ "q", "?", "<Tab>", "<S-Tab>", "]r", "[r", "gF", "gX", "gH", "gD", "gy", "gY", "gV" }) do
      assert_not_nil(maps[key], "default mapping '" .. key .. "' registered")
      assert_true(type(maps[key].desc) == "string" and maps[key].desc ~= "", "mapping '" .. key .. "' has desc")
    end

    -- Contextual help reflects active mappings and toggles cleanly
    local help_lines = Help.build_lines("response")
    local help_text = table.concat(help_lines, "\n")
    assert_true(help_text:find("Tab / Shift-Tab", 1, true) ~= nil, "help shows view switching")
    assert_true(help_text:find("[r / ]r", 1, true) ~= nil, "help shows history navigation")
    assert_true(help_text:find("gF", 1, true) ~= nil, "help shows filter keymap")

    Help.open("response")
    assert_true(Help.winid ~= nil and vim.api.nvim_win_is_valid(Help.winid), "help float opens")
    Help.close()
    assert_nil(Help.winid, "help float closes")
    reset_all()
  end)

  it("supports custom keymap overrides, individual disabling, and global disabling", function()
    reset_all()
    Nuntio.setup({
      ui = {
        keymaps = {
          filter = "gf",
          diff = false,
        },
      },
    })
    local r1 = make_resp()
    Store.add_response(r1)
    View.open()

    local maps = get_buf_maps(View.bufnr)
    assert_not_nil(maps["gf"], "custom override registered")
    assert_nil(maps["gF"], "replaced default removed")
    assert_nil(maps["gD"], "disabled mapping not registered")

    local help_text = table.concat(Help.build_lines("response"), "\n")
    assert_true(help_text:find("gf", 1, true) ~= nil, "help reflects custom key")
    assert_true(help_text:find("Compare with previous", 1, true) == nil, "help omits disabled action")

    -- Disable entire keymap set
    Nuntio.setup({ ui = { keymaps = { enabled = false } } })
    local maps_disabled = get_buf_maps(View.bufnr)
    assert_eq(next(maps_disabled), nil, "zero response mappings registered when disabled")
    reset_all()
  end)
end)

describe("UI Overhaul: Commands, Completion & Configuration Presets", function()
  it("supports presets, explicit option precedence, legacy migration, and invalid value fallbacks", function()
    reset_all()

    -- Default minimal preset
    Config.setup({})
    local cfg = Config.get()
    assert_eq(cfg.ui.preset, "minimal")
    assert_eq(cfg.ui.document.separators, false)
    assert_eq(cfg.ui.response.auto_open, true)
    assert_eq(cfg.ui.response.focus_on_run, false)

    -- Compact preset
    Config.setup({ ui = { preset = "compact" } })
    cfg = Config.get()
    assert_eq(cfg.ui.preset, "compact")
    assert_eq(cfg.ui.winbar.compact, true)
    assert_eq(cfg.ui.response.show_header, false)
    assert_eq(cfg.timeout, 60000, "presets do not change execution settings")

    -- Detailed preset with explicit override
    Config.setup({
      ui = {
        preset = "detailed",
        document = { separators = false },
        response = { width = 0.55 },
      },
    })
    cfg = Config.get()
    assert_eq(cfg.ui.preset, "detailed")
    assert_eq(cfg.ui.winbar.show_env, true, "preset default applied")
    assert_eq(cfg.ui.document.separators, false, "explicit option overrides preset")
    assert_eq(cfg.ui.response.width, 0.55, "explicit width overrides preset")

    -- Legacy options migrate cleanly
    Config.setup({
      inlay_icons = false,
      ui = {
        display_mode = "float",
        split_direction = "below",
        width = 0.6,
        winbar = false,
        default_view = "all",
      },
    })
    cfg = Config.get()
    assert_eq(cfg.ui.response.layout, "float")
    assert_eq(cfg.ui.response.position, "below")
    assert_eq(cfg.ui.response.width, 0.6)
    assert_eq(cfg.ui.winbar.enabled, false)
    assert_eq(cfg.ui.response.default_view, "headers_body")
    assert_eq(cfg.ui.document.execution_status, false)
    assert_not_nil(Config.get_deprecations()["ui.display_mode"])

    -- Invalid options fall back safely
    capture_notify(function()
      Config.setup({
        ui = {
          preset = "nonexistent",
          response = { layout = "invalid", position = "diagonal", width = -10, default_view = "bogus" },
        },
      })
    end)
    cfg = Config.get()
    assert_eq(cfg.ui.preset, "minimal")
    assert_eq(cfg.ui.response.layout, "split")
    assert_eq(cfg.ui.response.position, "right")
    assert_eq(cfg.ui.response.width, 0.45)
    assert_eq(cfg.ui.response.default_view, "body")
    reset_all()
  end)

  it("provides dynamic view completion, handles unavailable views, and fixes get_selected_env", function()
    reset_all()
    -- Regression test: get_selected_env must work without crashing (lualine integration)
    local env = Nuntio.get_selected_env()
    assert_eq(env, "dev")

    local plain = make_resp()
    Store.add_response(plain)
    Session.select(plain)

    local names_plain = View.get_view_completion_names(plain)
    assert_true(vim.tbl_contains(names_plain, "body"))
    assert_true(vim.tbl_contains(names_plain, "all"))
    assert_true(vim.tbl_contains(names_plain, "raw"))
    assert_true(not vim.tbl_contains(names_plain, "chain"), "chain hidden when irrelevant")
    assert_true(not vim.tbl_contains(names_plain, "tests"), "tests hidden when irrelevant")

    -- Requesting unavailable view explains why
    local msgs = capture_notify(function() View.set_view("chain") end)
    assert_true(msgs[1].msg:find("chain view is not available", 1, true) ~= nil)

    -- Selecting valid alias "all" activates "headers_body"
    View.set_view("all")
    assert_eq(View.active_view, "headers_body")
    assert_true(Session.is_showing_response(true))

    -- Default minimal document renders zero noisy separator rules on ### lines,
    -- while still highlighting ### request headings above tree-sitter @comment priority
    local http_buf = vim.api.nvim_create_buf(false, true)
    vim.bo[http_buf].filetype = "http"
    vim.api.nvim_buf_set_lines(http_buf, 0, -1, false, {
      "### Shared",
      "User-Agent: nuntio",
      "",
      "# Regular comment",
      "### Health",
      "GET https://api.example.com/health",
    })
    Dividers.render(http_buf)
    local sep_ns = vim.api.nvim_create_namespace("nuntio_dividers")
    local sep_marks = vim.api.nvim_buf_get_extmarks(http_buf, sep_ns, 0, -1, {})
    assert_eq(#sep_marks, 0, "no noisy dividers in default minimal preset")

    local sec_ns = vim.api.nvim_create_namespace("nuntio_sections")
    local sec_marks = vim.api.nvim_buf_get_extmarks(http_buf, sec_ns, 0, -1, { details = true })
    local found_hash, found_title, found_shared, found_inactive_bg = false, false, false, false
    for _, m in ipairs(sec_marks) do
      local row, details = m[2], m[4]
      if row == 0 and details.hl_group == "NuntioSharedKeyword" then
        found_shared = true
      elseif row == 4 and details.hl_group == "NuntioDividerIcon" and details.priority > 100 then
        found_hash = true
      elseif row == 4 and details.hl_group == "NuntioDividerText" and details.priority > 100 then
        found_title = true
      end
      if details.line_hl_group then
        found_inactive_bg = true
      end
      assert_true(row ~= 3, "regular # comment is not styled as a ### section heading")
    end
    assert_true(found_shared, "### Shared gets NuntioSharedKeyword highlight")
    assert_true(found_hash, "### gets NuntioDividerIcon highlight above tree-sitter priority")
    assert_true(found_title, "heading title gets NuntioDividerText highlight above tree-sitter priority")
    assert_true(not found_inactive_bg, "inactive ### headings have no full-line background bar")

    -- Foreground-only highlights should not force a background color
    local div_text_hl = vim.api.nvim_get_hl(0, { name = "NuntioDividerText", link = false })
    local div_icon_hl = vim.api.nvim_get_hl(0, { name = "NuntioDividerIcon", link = false })
    assert_nil(div_text_hl.bg, "NuntioDividerText has no forced background")
    assert_nil(div_icon_hl.bg, "NuntioDividerIcon has no forced background")

    -- Only the cursor-active request heading receives NuntioActiveSectionLine
    vim.api.nvim_set_current_buf(http_buf)
    vim.api.nvim_win_set_cursor(0, { 5, 0 })
    Dividers.render_active(http_buf, true)
    local active_ns = vim.api.nvim_create_namespace("nuntio_active_request")
    local active_marks = vim.api.nvim_buf_get_extmarks(http_buf, active_ns, 0, -1, { details = true })
    local found_active_line = false
    for _, m in ipairs(active_marks) do
      if m[2] == 4 and m[4].line_hl_group == "NuntioActiveSectionLine" then
        found_active_line = true
      end
    end
    assert_true(found_active_line, "active request heading receives NuntioActiveSectionLine")

    -- Verify :Nuntio user command registration & native cmdline completion
    dofile("plugin/nuntio.lua")
    local sub_comp = vim.fn.getcompletion("Nuntio ", "cmdline")
    assert_true(vim.tbl_contains(sub_comp, "open"), "subcommand 'open' completable")
    assert_true(vim.tbl_contains(sub_comp, "toggle"), "subcommand 'toggle' completable")
    assert_true(vim.tbl_contains(sub_comp, "focus"), "subcommand 'focus' completable")
    assert_true(vim.tbl_contains(sub_comp, "response"), "subcommand 'response' completable")
    assert_true(vim.tbl_contains(sub_comp, "last"), "subcommand 'last' completable")
    assert_true(vim.tbl_contains(sub_comp, "view"), "subcommand 'view' completable")
    assert_true(vim.tbl_contains(sub_comp, "help"), "subcommand 'help' completable")
    assert_true(not vim.tbl_contains(sub_comp, "toggle_view"), "deprecated toggle_view hidden from top-level completion")

    local view_comp = vim.fn.getcompletion("Nuntio view ", "cmdline")
    assert_true(vim.tbl_contains(view_comp, "body"))
    assert_true(vim.tbl_contains(view_comp, "headers"))
    assert_true(vim.tbl_contains(view_comp, "all"))
    assert_true(vim.tbl_contains(view_comp, "stats"))
    assert_true(vim.tbl_contains(view_comp, "raw"))
    assert_true(not vim.tbl_contains(view_comp, "chain"))

    pcall(vim.api.nvim_buf_delete, http_buf, { force = true })
    reset_all()
  end)

  it("handles float layout, horizontal splits, resize events, tab switches, and legacy toggle_view", function()
    reset_all()
    local r1 = make_resp({
      name = "Product by SKU",
      method = "GET",
      url = "https://api.example.com/api/products/999999999",
      status = 404,
      status_text = "Not Found",
      time = 2604,
      stats = { size_download = 36 },
      body = '{"detail": "Not found"}',
    })
    Store.add_response(r1)

    -- 1. Floating layout opens without stealing focus by default
    local editor_win = vim.api.nvim_get_current_win()
    Config.setup({ ui = { response = { layout = "float", width = 0.5, height = 0.5 } } })
    View.open()
    assert_true(Session.is_showing_response(true))
    assert_eq(vim.api.nvim_win_get_config(View.winid).relative, "editor", "opened as float")
    assert_eq(vim.api.nvim_get_current_win(), editor_win, "float preserves editor focus")
    View.close()

    -- 2. Horizontal split (below) + WinResized dynamic winbar adaptation
    Config.setup({ ui = { response = { layout = "split", position = "below", height = 0.4 } } })
    View.open()
    assert_true(Session.is_showing_response(true))
    assert_eq(vim.api.nvim_win_get_config(View.winid).relative, "", "opened as split")

    -- Trigger WinResized and verify winbar stays valid and bounded
    vim.api.nvim_exec_autocmds("WinResized", { modeline = false })
    local wb = vim.api.nvim_get_option_value("winbar", { win = View.winid })
    local win_w = vim.api.nvim_win_get_width(View.winid)
    assert_true(Format.display_width(wb) <= win_w, "winbar fits split width after WinResized")
    View.close()

    -- 3. Tabpage isolation: opening in tab 1 then switching to tab 2 opens in tab 2 cleanly
    Config.setup({ ui = { response = { layout = "split", position = "right" } } })
    View.open()
    local tab1 = vim.api.nvim_get_current_tabpage()
    vim.cmd("tabnew")
    local tab2 = vim.api.nvim_get_current_tabpage()
    assert_true(tab1 ~= tab2)
    View.open()
    assert_eq(vim.api.nvim_get_current_tabpage(), tab2, "did not jump back to tab 1")
    assert_eq(vim.api.nvim_win_get_tabpage(View.winid), tab2, "opened response window in current tab")
    View.close()
    vim.cmd("tabclose")

    -- 4. Legacy toggle_view preserves old behavior (opens latest if closed, swaps body/headers if open)
    View.close()
    capture_notify(function()
      View.toggle_view()
    end)
    assert_true(Session.is_showing_response(true), "legacy toggle_view opens when closed")
    assert_eq(View.active_view, "body")
    capture_notify(function()
      View.toggle_view()
    end)
    assert_eq(View.active_view, "headers", "legacy toggle_view switches body -> headers when open")

    reset_all()
  end)
end)

describe("UI Overhaul: Response Rendering, Lossless JSON, Mixed Highlighting & Isolation", function()
  it("formats JSON losslessly preserving key order, 64-bit ints, lexical numbers, nulls, and escapes", function()
    local Utils = require("nuntio.utils")
    local raw = '{"z_big":9007199254740993,"a_price":19.90,"sci":1e-5,"nil_val":null,"ok":true,"empty_obj":{},"empty_arr":[],"msg":"line1\\n\\"quoted\\"\\\\slash\\u00e9"}'
    local formatted = Utils.format_json(raw)

    local z_pos = formatted:find('"z_big": 9007199254740993', 1, true)
    local a_pos = formatted:find('"a_price": 19.90', 1, true)
    assert_true(z_pos ~= nil, "preserves 64-bit integer verbatim without float precision loss")
    assert_true(a_pos ~= nil, "preserves trailing decimal zeros verbatim")
    assert_true(z_pos < a_pos, "preserves original object key order instead of sorting")
    assert_true(formatted:find('"sci": 1e-5', 1, true) ~= nil, "preserves scientific notation verbatim")
    assert_true(formatted:find('"nil_val": null', 1, true) ~= nil, "preserves null literal")
    assert_true(formatted:find('"empty_obj": {}', 1, true) ~= nil, "formats empty object cleanly")
    assert_true(formatted:find('"empty_arr": []', 1, true) ~= nil, "formats empty array cleanly")
    assert_true(formatted:find('"msg": "line1\\n\\"quoted\\"\\\\slash\\u00e9"', 1, true) ~= nil, "preserves RFC 8259 string escapes verbatim")

    -- Standards-compliant Lua table encoding via Utils.json_encode (vim.NIL -> null, valid JSON escapes)
    local encoded = Utils.json_encode({ empty = vim.NIL, text = 'a\nb"c\\d', flag = false }, true)
    local decoded = vim.json.decode(encoded)
    assert_eq(decoded.empty, vim.NIL, "vim.NIL round-trips as JSON null")
    assert_eq(decoded.text, 'a\nb"c\\d', "strings with newlines/quotes/backslashes are valid JSON (no Lua %q bugs)")
    assert_eq(decoded.flag, false)

    -- Invalid / truncated JSON is returned unchanged without crashing
    local bad = '{"unterminated": 123'
    assert_eq(Utils.format_json(bad), bad, "invalid JSON returned unchanged")
  end)

  it("unifies Body and All rendering: formats JSON, applies filters, handles binary/empty/max_size, and avoids duplication", function()
    reset_all()
    local minified = '{"z_key":9007199254740993,"a_key":"hello","items":[{"id":1,"name":"Alpha"}]}'
    local resp = make_resp({
      name = "Simple search",
      method = "GET",
      url = "https://api.example.com/api/produtos/busca",
      status = 200,
      status_text = "OK",
      http_version = "HTTP/2",
      time = 1630,
      headers = { ["content-type"] = "application/json", ["content-length"] = tostring(#minified) },
      raw_headers = "HTTP/2 200\nContent-Type: application/json\nCache-Control: private\n\n",
      body = minified,
    })
    Store.add_response(resp)

    -- Compare Body and All view formatted payloads
    View.active_view = "body"
    View.display(resp)
    local body_lines = vim.api.nvim_buf_get_lines(View.bufnr, 0, -1, false)
    assert_true(#body_lines > 4, "Body view formats minified JSON across multiple lines")
    assert_eq(body_lines[1], "{")

    View.switch_view("headers_body")
    local all_lines = vim.api.nvim_buf_get_lines(View.bufnr, 0, -1, false)
    local all_text = table.concat(all_lines, "\n")

    -- All view displays clean structured sections with real captured protocol and NO fabricated HTTP/1.1 or ### method/url
    assert_true(all_lines[1]:find("RESPONSE HEADERS", 1, true) ~= nil, "All view starts with RESPONSE HEADERS")
    assert_true(all_lines[1]:find("HTTP/2", 1, true) ~= nil, "All view preserves captured HTTP/2 protocol")
    assert_true(all_text:find("HTTP/1.1", 1, true) == nil, "All view does NOT fabricate HTTP/1.1")
    assert_true(all_text:find("### GET", 1, true) == nil, "All view does NOT repeat ### METHOD URL")
    assert_true(all_text:find("RESPONSE BODY", 1, true) ~= nil and all_text:find("JSON", 1, true) ~= nil, "All view labels JSON body section")

    -- Body section inside All view matches Body view line-for-line
    local body_start_idx = nil
    for i, l in ipairs(all_lines) do
      if l:find("RESPONSE BODY", 1, true) then
        body_start_idx = i + 1
        break
      end
    end
    assert_true(body_start_idx ~= nil, "located body section start")
    local all_body_slice = {}
    for i = body_start_idx, #all_lines do
      table.insert(all_body_slice, all_lines[i])
    end
    assert_eq(#all_body_slice, #body_lines, "All view body has same line count as Body view")
    for i = 1, #body_lines do
      assert_eq(all_body_slice[i], body_lines[i], "All view body line " .. i .. " matches Body view")
    end

    -- Active filter applies consistently in All view too
    Session.set_filter("$.items[0]", resp)
    View.refresh(true)
    local filtered_all = table.concat(vim.api.nvim_buf_get_lines(View.bufnr, 0, -1, false), "\n")
    assert_true(filtered_all:find("FILTERED", 1, true) ~= nil, "All view indicates filtered body")
    assert_true(filtered_all:find('"name": "Alpha"', 1, true) ~= nil, "All view renders filtered JSON body")
    assert_true(filtered_all:find("z_key", 1, true) == nil, "All view excludes unfiltered fields")
    Session.clear_filter(resp)

    -- Response without captured protocol omits protocol instead of fabricating HTTP/1.1
    local no_proto_resp = make_resp({
      name = "No proto",
      raw_headers = "Content-Type: application/json\n",
      body = '{"ok":true}',
    })
    Store.add_response(no_proto_resp)
    View.select_response(no_proto_resp, { open = true, force = true })
    local no_proto_line1 = vim.api.nvim_buf_get_lines(View.bufnr, 0, 1, false)[1]
    assert_eq(no_proto_line1, "RESPONSE HEADERS", "omits protocol when uncaptured")
    assert_true(no_proto_line1:find("HTTP/1.1", 1, true) == nil, "never fabricates HTTP/1.1")

    -- Binary response handled consistently in All view
    local bin_resp = make_resp({
      name = "Binary PNG",
      headers = { ["content-type"] = "image/png" },
      raw_headers = "HTTP/3 200\nContent-Type: image/png\n",
      body = "\137PNG\r\n\26\n\0\0\0\rIHDR",
    })
    Store.add_response(bin_resp)
    View.select_response(bin_resp, { open = true, force = true })
    local bin_text = table.concat(vim.api.nvim_buf_get_lines(View.bufnr, 0, -1, false), "\n")
    assert_true(bin_text:find("RESPONSE HEADERS", 1, true) ~= nil and bin_text:find("HTTP/3", 1, true) ~= nil, "preserves HTTP/3")
    assert_true(bin_text:find("RESPONSE BODY", 1, true) ~= nil and bin_text:find("BINARY", 1, true) ~= nil, "labels binary body")
    assert_true(bin_text:find("Binary response", 1, true) ~= nil, "shows unified binary notice")

    -- Stats view displays captured protocol when present
    View.switch_view("stats")
    local stats_text = table.concat(vim.api.nvim_buf_get_lines(View.bufnr, 0, -1, false), "\n")
    assert_true(stats_text:find("Protocol:", 1, true) ~= nil and stats_text:find("HTTP/3", 1, true) ~= nil, "Stats view shows captured protocol")

    reset_all()
  end)

  it("highlights headers and body independently in All view without bleed or stale syntax on tab switches", function()
    reset_all()
    vim.cmd("syntax enable")

    local resp = make_resp({
      name = "Mixed Highlight Test",
      http_version = "HTTP/2",
      headers = { ["content-type"] = "application/json" },
      raw_headers = "HTTP/2 200\nContent-Type: application/json\nCache-Control: private\n\n",
      body = '{"name":"Alice","count":42,"active":true,"empty":null}',
    })
    Store.add_response(resp)

    View.active_view = "headers_body"
    View.display(resp)
    local buf = View.bufnr
    local win = View.winid

    -- Headers have semantic extmarks in nuntio_view_content
    local content_ns = vim.api.nvim_create_namespace("nuntio_view_content")
    local marks = vim.api.nvim_buf_get_extmarks(buf, content_ns, 0, -1, { details = true })
    local hls = {}
    for _, m in ipairs(marks) do
      if m[4] and m[4].hl_group then
        hls[m[4].hl_group] = true
      end
    end
    assert_true(hls["NuntioResponseSection"], "section headings highlighted")
    assert_true(hls["NuntioHeaderKey"], "header keys highlighted")
    assert_true(hls["NuntioHeaderDelim"], "header delimiter highlighted")
    assert_true(hls["NuntioHeaderVal"], "header values highlighted")

    -- Find the line containing `"name": "Alice"` and verify body language highlighting (Tree-sitter or Vim syntax)
    local all_lines = vim.api.nvim_buf_get_lines(buf, 0, -1, false)
    local name_lnum = nil
    for i, l in ipairs(all_lines) do
      if l:find('"name"', 1, true) then
        name_lnum = i
        break
      end
    end
    assert_true(name_lnum ~= nil, "found formatted JSON key line")

    local has_ts = vim.treesitter.highlighter and vim.treesitter.highlighter.active[buf] ~= nil
    if has_ts then
      local ts_body = vim.inspect_pos(buf, name_lnum - 1, 3).treesitter
      local ts_hdr = vim.inspect_pos(buf, 1, 2).treesitter
      assert_true(#ts_body > 0, "Tree-sitter highlights JSON body region")
      assert_eq(#ts_hdr, 0, "Tree-sitter does not bleed into HTTP header lines")
    else
      local syn_hdr = vim.api.nvim_win_call(win, function()
        return vim.fn.synIDattr(vim.fn.synID(2, 1, 1), "name")
      end)
      local syn_key = vim.api.nvim_win_call(win, function()
        return vim.fn.synIDattr(vim.fn.synID(name_lnum, 4, 1), "name")
      end)
      assert_eq(syn_hdr, "", "Vim JSON syntax does not bleed into HTTP header lines")
      assert_true(syn_key:match("json") ~= nil, "Vim syntax fallback highlights JSON body region (got: " .. syn_key .. ")")
    end

    -- Switch to Body -> Headers -> Stats -> All to ensure clean teardown and no errors
    View.switch_view("body")
    assert_eq(vim.bo[buf].filetype, "json", "Body view restores pure json filetype")
    View.switch_view("headers")
    assert_eq(vim.bo[buf].filetype, "nuntio_headers", "Headers view uses isolated nuntio_headers filetype")
    local hdr_marks = vim.api.nvim_buf_get_extmarks(buf, content_ns, 0, -1, { details = true })
    assert_true(#hdr_marks > 0, "Headers view receives semantic extmarks")
    local found_proto_hl, found_status_hl = false, false
    for _, m in ipairs(hdr_marks) do
      local row, col, details = m[2], m[3], m[4]
      if row == 0 and col == 0 and details.end_col == 6 and details.hl_group == "NuntioHelpSection" then
        found_proto_hl = true
      elseif row == 0 and col == 7 and details.hl_group == "NuntioStatus2xx" then
        found_status_hl = true
      end
    end
    assert_true(found_proto_hl, "Headers status line highlights HTTP/2 protocol at exact span")
    assert_true(found_status_hl, "Headers status line highlights 200 status with NuntioStatus2xx (not NuntioStatusError)")
    View.switch_view("headers_body")
    assert_eq(vim.bo[buf].filetype, "nuntio_response", "All view uses isolated nuntio_response filetype")

    reset_all()
  end)

  it("isolates response buffers from document decorations, LSP attachment, and HTTP source detection", function()
    reset_all()
    local Utils = require("nuntio.utils")
    local Lsp = require("nuntio.lsp")

    local resp = make_resp({
      name = "Isolation Check",
      raw_headers = "HTTP/2 200\nContent-Type: application/json\n\n",
      body = '{"ok":true}',
    })
    Store.add_response(resp)
    View.display(resp)
    local buf = View.bufnr

    for _, view_id in ipairs({ "body", "headers", "headers_body", "stats", "verbose" }) do
      View.switch_view(view_id)
      assert_true(not Utils.is_http_document(buf), "response buffer is never treated as HTTP source document in view=" .. view_id)
      local ft = vim.bo[buf].filetype
      assert_true(ft ~= "http" and ft ~= "rest", "response buffer never uses http/rest filetype in view=" .. view_id .. " (got: " .. ft .. ")")

      -- Attempting to render document decorations or attach LSP must be a strict no-op
      Dividers.render(buf)
      local sec_marks = vim.api.nvim_buf_get_extmarks(buf, vim.api.nvim_create_namespace("nuntio_sections"), 0, -1, {})
      local act_marks = vim.api.nvim_buf_get_extmarks(buf, vim.api.nvim_create_namespace("nuntio_active_request"), 0, -1, {})
      assert_eq(#sec_marks, 0, "no document section extmarks on response buffer")
      assert_eq(#act_marks, 0, "no active-request document markers on response buffer")
      assert_nil(Lsp.attach(buf), "LSP never attaches to response buffer")
    end

    reset_all()
  end)

  it("removes duplicated response metrics from virtual header when winbar is enabled, and restores them when winbar is disabled", function()
    reset_all()
    local resp = make_resp({
      name = "Search products",
      method = "GET",
      url = "https://api.example.com/api/products",
      status = 200,
      status_text = "OK",
      time = 1630,
      stats = { size_download = 6100 },
      body = '{"items":[]}',
    })
    Store.add_response(resp)

    local function header_virt_text(buf)
      local ns = vim.api.nvim_create_namespace("nuntio_response_header")
      local marks = vim.api.nvim_buf_get_extmarks(buf, ns, 0, -1, { details = true })
      local lines = {}
      for _, m in ipairs(marks) do
        if m[4] and m[4].virt_lines then
          for _, vl in ipairs(m[4].virt_lines) do
            local parts = {}
            for _, chunk in ipairs(vl) do
              table.insert(parts, chunk[1])
            end
            table.insert(lines, table.concat(parts))
          end
        end
      end
      return table.concat(lines, "\n")
    end

    -- 1. Winbar enabled (default): virtual header has title + method/endpoint, NOT duplicated status/duration/size
    Config.setup({ ui = { preset = "minimal" } })
    View.display(resp)
    local text_with_wb = header_virt_text(View.bufnr)
    assert_true(text_with_wb:find("Search products", 1, true) ~= nil, "virtual header keeps request title")
    assert_true(text_with_wb:find("GET", 1, true) ~= nil and text_with_wb:find("/api/products", 1, true) ~= nil, "virtual header keeps method and endpoint")
    assert_true(text_with_wb:find("200 OK", 1, true) == nil, "virtual header does not duplicate status shown in winbar")
    assert_true(text_with_wb:find("1.63s", 1, true) == nil, "virtual header does not duplicate duration shown in winbar")
    assert_true(text_with_wb:find("6.1 KB", 1, true) == nil, "virtual header does not duplicate size shown in winbar")

    -- 2. Winbar disabled: virtual header restores status/duration/size so metrics remain visible
    Config.setup({ ui = { winbar = { enabled = false } } })
    View.refresh(true)
    local text_no_wb = header_virt_text(View.bufnr)
    assert_true(text_no_wb:find("200 OK", 1, true) ~= nil, "virtual header shows status when winbar is disabled")
    assert_true(text_no_wb:find("1.63s", 1, true) ~= nil, "virtual header shows duration when winbar is disabled")
    assert_true(text_no_wb:find("6.1 KB", 1, true) ~= nil, "virtual header shows size when winbar is disabled")

    reset_all()
  end)

  it("captures actual HTTP protocol versions including HTTP/2, HTTP/3, and redirect chains in Curl.parse_raw_headers", function()
    local Curl = require("nuntio.transport.curl")

    local s1, st1, h1, p1 = Curl.parse_raw_headers("HTTP/2 200\r\ncontent-type: application/json\r\n\r\n")
    assert_eq(s1, 200)
    assert_eq(st1, "")
    assert_eq(p1, "HTTP/2")
    assert_eq(h1["content-type"], "application/json")

    local s2, st2, _, p2 = Curl.parse_raw_headers("HTTP/1.1 301 Moved Permanently\r\nLocation: https://ex.com\r\n\r\nHTTP/3 200\r\nContent-Type: text/plain\r\n\r\n")
    assert_eq(s2, 200)
    assert_eq(st2, "")
    assert_eq(p2, "HTTP/3", "preserves final response protocol across redirect chain")

    local s3, _, _, p3 = Curl.parse_raw_headers("Content-Type: text/plain\n")
    assert_eq(s3, 0)
    assert_nil(p3, "returns nil when no HTTP status line is present")
  end)
end)
