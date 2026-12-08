local Config = require("nuntio.config")
local Curl = require("nuntio.transport.curl")
local Document = require("nuntio.parser.document")
local Native = require("nuntio.transport.native")
local RequestIndex = require("nuntio.parser.request_index")
local RequestVars = require("nuntio.parser.request_vars")
local Runner = require("nuntio.runner")
local Session = require("nuntio.ui.session")
local Store = require("nuntio.store")
local Transport = require("nuntio.transport")
local Utils = require("nuntio.utils")

local root = vim.fn.fnamemodify(debug.getinfo(1, "S").source:sub(2), ":p:h:h:h")

local function find_native_binary()
  local candidates = {}
  if vim.env.NUNTIO_NATIVE_BIN and vim.env.NUNTIO_NATIVE_BIN ~= "" then
    candidates[#candidates + 1] = vim.env.NUNTIO_NATIVE_BIN
  end
  candidates[#candidates + 1] = root .. "/cli/target/debug/nuntio"
  candidates[#candidates + 1] = root .. "/cli/target/release/nuntio"
  candidates[#candidates + 1] = root .. "/cli/target/debug/nuntio.exe"
  candidates[#candidates + 1] = root .. "/cli/target/release/nuntio.exe"
  candidates[#candidates + 1] = "nuntio"

  for _, candidate in ipairs(candidates) do
    if vim.fn.executable(candidate) == 1 then
      return candidate
    end
  end
  return nil
end

describe("Native Transport Backend (Validation, Protocol, and Parity)", function()
  it("keeps curl as default transport and validates transport config", function()
    Config.setup({})
    assert_eq(Config.get().transport, "curl")
    assert_eq(Config.get().native_path, "nuntio")
    assert_eq(Transport.get_name(), "curl")

    Config.setup({ transport = "native", native_path = "/custom/nuntio" })
    assert_eq(Config.get().transport, "native")
    assert_eq(Config.get().native_path, "/custom/nuntio")
    assert_eq(Transport.get_name(), "native")

    Config.setup({ transport = "invalid-backend" })
    assert_eq(Config.get().transport, "curl")

    Config.setup({})
  end)

  it("rejects incompatible directives before sending and identifies the curl option", function()
    local ok1, err1 = Native.validate_request({
      method = "GET",
      url = "https://example.com",
      headers = {},
      body = "",
      metadata = { ["curl-location"] = { "" } },
    })
    assert_eq(ok1, false)
    assert_true(err1:find("# @curl-location", 1, true) ~= nil, err1)
    assert_true(err1:find("--location", 1, true) ~= nil, err1)

    local ok2, err2 = Native.validate_request({
      method = "GET",
      url = "https://example.com",
      headers = {},
      body = "",
      metadata = { ["curl-k"] = { "" } },
    })
    assert_eq(ok2, false)
    assert_true(err2:find("-k", 1, true) ~= nil, err2)

    local ok3, err3 = Native.validate_request({
      method = "GET",
      url = "https://example.com",
      headers = {},
      body = "",
      metadata = { ["cookie-jar"] = { "./cookies.jar" } },
    })
    assert_eq(ok3, false)
    assert_true(err3:find("# @cookie-jar", 1, true) ~= nil, err3)

    local ok4, err4 = Native.validate_request({
      method = "GET",
      url = "https://example.com",
      http_version = "HTTP/3",
      headers = {},
      body = "",
      metadata = {},
    })
    assert_eq(ok4, false)
    assert_true(err4:find("HTTP/3", 1, true) ~= nil, err4)

    local ok5, err5 = Native.validate_request({
      method = "POST",
      url = "https://example.com/upload",
      headers = { ["Content-Type"] = "multipart/form-data" },
      body = "title = Report\nfile = < ./report.pdf",
      metadata = {},
    })
    assert_eq(ok5, false)
    assert_true(err5:find("multipart", 1, true) ~= nil, err5)

    -- `# @no-cookie-jar` and normal HTTP/2 requests are compatible.
    local ok6, err6 = Native.validate_request({
      method = "GET",
      url = "https://example.com/events",
      http_version = "HTTP/2",
      headers = { Accept = "text/event-stream" },
      body = "",
      metadata = { ["no-cookie-jar"] = { "" } },
    })
    assert_eq(ok6, true)
    assert_nil(err6)
  end)

  it("reports missing native executable as a setup error without falling back to curl", function()
    Config.setup({ transport = "native", native_path = "/nonexistent/nuntio-missing-bin" })
    local curl_calls = 0
    local orig_curl = Curl.execute
    Curl.execute = function() curl_calls = curl_calls + 1 end

    local done, got_res, got_err
    Transport.execute({
      method = "GET",
      url = "http://127.0.0.1:1/never",
      headers = {},
      body = "",
      metadata = {},
    }, function(res, err)
      done, got_res, got_err = true, res, err
    end)

    vim.wait(1000, function() return done end, 10)
    Curl.execute = orig_curl
    Config.setup({})

    assert_true(done, "callback invoked")
    assert_nil(got_res)
    assert_true(got_err and got_err:find("not found", 1, true) ~= nil, tostring(got_err))
    assert_eq(curl_calls, 0, "must never fall back to curl")
  end)

  it("treats unsupported protocol version and unexpected process exit as errors", function()
    if vim.fn.executable("python3") ~= 1 or vim.fn.has("win32") == 1 then
      return
    end
    local tmp_dir = vim.fn.tempname()
    vim.fn.mkdir(tmp_dir, "p")

    -- 1. Fake binary emitting protocol version 99
    local bad_ver_script = tmp_dir .. "/fake_bad_ver"
    Utils.write_file(bad_ver_script, table.concat({
      "#!/usr/bin/env python3",
      "import sys",
      "sys.stdin.read()",
      'print(\'{"version":99,"type":"headers","status":200,"http_version":"HTTP/1.1","headers":[]}\', flush=True)',
    }, "\n") .. "\n")
    vim.fn.setfperm(bad_ver_script, "rwxr-xr-x")

    Config.setup({ transport = "native", native_path = bad_ver_script })
    local done1, res1, err1
    Native.execute({
      method = "GET",
      url = "http://127.0.0.1:1/test",
      headers = {},
      body = "",
      metadata = {},
    }, function(res, err)
      done1, res1, err1 = true, res, err
    end)
    assert_true(vim.wait(2000, function() return done1 end, 10))
    assert_nil(res1)
    assert_true(err1 and err1:find("Unsupported native transport protocol version", 1, true) ~= nil, tostring(err1))

    -- 2. Fake binary that emits SSE headers + one chunk, then exits without an `end` record (interruption)
    local crash_script = tmp_dir .. "/fake_crash"
    Utils.write_file(crash_script, table.concat({
      "#!/usr/bin/env python3",
      "import sys",
      "sys.stdin.read()",
      'print(\'{"version":1,"type":"headers","status":200,"http_version":"HTTP/1.1","headers":[{"name":"content-type","value":"text/event-stream"}]}\', flush=True)',
      'print(\'{"version":1,"type":"chunk","encoding":"base64","data":"ZGF0YTogaGkKCg=="}\', flush=True)',
      "sys.exit(1)",
    }, "\n") .. "\n")
    vim.fn.setfperm(crash_script, "rwxr-xr-x")

    Config.setup({ transport = "native", native_path = crash_script })
    local done2, res2, err2
    Native.execute({
      method = "GET",
      url = "http://127.0.0.1:1/events",
      headers = { Accept = "text/event-stream" },
      body = "",
      metadata = {},
    }, function(res, err)
      done2, res2, err2 = true, res, err
    end, function() end)
    assert_true(vim.wait(2000, function() return done2 end, 10))
    assert_nil(err2)
    assert_not_nil(res2)
    assert_eq(res2.stream.state, "error")
    assert_eq(res2.body, "data: hi\n\n")

    Config.setup({})
    vim.fn.delete(tmp_dir, "rf")
  end)

  local native_bin = find_native_binary()
  if not native_bin then
    return
  end

  -- Live end-to-end Neovim + real `nuntio` binary tests against a local HTTP server
  local py_code = [[
import http.server, socketserver, threading, json

release_events = threading.Event()
hits = {"total": 0}

class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        hits["total"] += 1
        if self.path == "/hits":
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(json.dumps(hits).encode("utf-8"))
            return
        if self.path in ("/events", "/events-quiet", "/events-dropped"):
            self.protocol_version = "HTTP/1.1"
            self.close_connection = True
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream; charset=utf-8")
            self.send_header("Transfer-Encoding", "chunked")
            self.send_header("Connection", "close")
            self.end_headers()
            if self.path == "/events-quiet":
                threading.Event().wait(5)
                return
            try:
                for chunk in (b"event: update\r\ndata: fir", b"st\r\n\r\n"):
                    self.wfile.write(b"%x\r\n" % len(chunk) + chunk + b"\r\n")
                    self.wfile.flush()
                if self.path == "/events-dropped":
                    return
                release_events.wait(5)
                chunk = b"data: second\n\n"
                self.wfile.write(b"%x\r\n" % len(chunk) + chunk + b"\r\n0\r\n\r\n")
            except OSError:
                pass
            return
        if self.path == "/release-events":
            release_events.set()
            self.send_response(204)
            self.end_headers()
            return
        if self.path == "/reset-events":
            release_events.clear()
            self.send_response(204)
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("X-Backend", "native-e2e")
        self.end_headers()
        self.wfile.write(json.dumps({"status": "ok", "user_id": 42, "path": self.path}).encode("utf-8"))

    def do_POST(self):
        hits["total"] += 1
        length = int(self.headers.get("content-length", 0))
        body = self.rfile.read(length).decode("utf-8")
        self.send_response(201)
        self.send_header("Content-Type", "application/json")
        self.send_header("Set-Cookie", "sid=native_cookie; Path=/")
        self.end_headers()
        self.wfile.write(json.dumps({"created": True, "echo": body}).encode("utf-8"))

    def log_message(self, format, *args):
        pass

class ReusableServer(socketserver.ThreadingTCPServer):
    allow_reuse_address = True

server = ReusableServer(("127.0.0.1", 19879), Handler)
server.serve_forever()
]]
  local srv_job = vim.system({ "python3", "-c", py_code })
  local started = false
  for _ = 1, 30 do
    local conn = vim.uv.new_tcp()
    conn:connect("127.0.0.1", 19879, function(err)
      if not err then started = true end
      conn:close()
    end)
    vim.wait(50, function() return started end)
    if started then break end
  end

  local function with_native(fn)
    Config.setup({ transport = "native", native_path = native_bin })
    local orig_curl = Curl.execute
    local curl_calls = 0
    Curl.execute = function() curl_calls = curl_calls + 1 end
    local ok, err = pcall(fn, function() return curl_calls end)
    Curl.execute = orig_curl
    Config.setup({})
    if not ok then error(err, 0) end
  end

  it("runs an unsaved .http buffer with assertions and chaining through native transport", function()
    with_native(function(get_curl_calls)
      Store.clear_history()
      local bufnr = vim.api.nvim_create_buf(false, true)
      vim.api.nvim_buf_set_lines(bufnr, 0, -1, false, {
        "@base = http://127.0.0.1:19879",
        "",
        "### Login",
        "# @name unsaved_user",
        "# @assert status == 200",
        "# @assert header X-Backend == native-e2e",
        "# @assert body $.user_id == 42",
        "GET {{base}}/user",
        "Accept: application/json",
        "",
        "### Create with chained user_id",
        "# @assert status == 201",
        "POST {{base}}/items",
        "Content-Type: application/json",
        "",
        '{"owner": {{unsaved_user.response.body.$.user_id}}}',
      })
      local lines = vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
      local blocks, doc_vars = Document.parse_document(lines)

      local done, ok_res, final_resp
      Runner.run_block(blocks[2], doc_vars, bufnr, vim.uv.cwd(), nil, function(ok, resp)
        done, ok_res, final_resp = true, ok, resp
      end, blocks)

      assert_true(vim.wait(4000, function() return done end, 20), "chained request completed")
      assert_eq(ok_res, true)
      assert_not_nil(final_resp)
      assert_eq(final_resp.status, 201)
      assert_eq(final_resp.json.created, true)
      assert_eq(final_resp.json.echo, '{"owner": 42}')
      assert_eq(final_resp.cookies.sid.value, "native_cookie")
      assert_eq(final_resp.assertions.passed, 1)
      assert_eq(final_resp.assertions.failed, 0)
      assert_eq(get_curl_calls(), 0, "curl must not be invoked in native mode")

      vim.api.nvim_buf_delete(bufnr, { force = true })
    end)
  end)

  it("blocks incompatible # @curl-* flags in native mode before any transfer", function()
    with_native(function(get_curl_calls)
      local before_out = vim.system({ "curl", "-sS", "http://127.0.0.1:19879/hits" }):wait(2500)
      local before_hits = vim.json.decode(before_out.stdout).total

      local notifications = {}
      local orig_notify = vim.notify
      vim.notify = function(msg) notifications[#notifications + 1] = tostring(msg) end

      local blocks, doc_vars = Document.parse_document({
        "# @curl-insecure",
        "GET http://127.0.0.1:19879/never-reached",
      })
      local done, ok_res, resp
      Runner.run_block(blocks[1], doc_vars, 0, vim.uv.cwd(), nil, function(ok, r)
        done, ok_res, resp = true, ok, r
      end, blocks)

      assert_true(vim.wait(1000, function() return done end, 10))
      vim.notify = orig_notify

      local after_out = vim.system({ "curl", "-sS", "http://127.0.0.1:19879/hits" }):wait(2500)
      local after_hits = vim.json.decode(after_out.stdout).total

      assert_eq(ok_res, false)
      assert_nil(resp)
      assert_eq(get_curl_calls(), 0)
      -- Only our own `/hits` probe incremented hits (0 outbound hits from Runner)
      assert_eq(after_hits, before_hits + 1, "incompatible directive must not send any HTTP request")
      local combined = table.concat(notifications, "\n")
      assert_true(combined:find("--insecure", 1, true) ~= nil, "expected --insecure diagnostic, got: " .. combined)
    end)
  end)

  local function run_native_sse(on_complete, path)
    Session.set_active_view("body")
    local bufnr = vim.api.nvim_get_current_buf()
    local blocks, doc_vars = Document.parse_document({
      "# @name native_feed",
      "GET http://127.0.0.1:19879" .. (path or "/events"),
      "accept: application/json, Text/Event-Stream",
      "",
      "### Dependent",
      "POST http://127.0.0.1:19879/items",
      "Content-Type: text/plain",
      "",
      "{{native_feed.response.body.*}}",
    })
    Runner.run_block(blocks[1], doc_vars, bufnr, vim.uv.cwd(), nil, on_complete, blocks)
    return { bufnr = bufnr, all_blocks = blocks, index = RequestIndex.build(blocks) }
  end

  it("streams SSE live, handles quiet open state, cancellation, disconnection, and completion via native", function()
    with_native(function(get_curl_calls)
      -- 1. Quiet stream opens showing "Waiting for events…" before any body arrives, then cancels cleanly
      local done_q, resp_q
      run_native_sse(function(_, r) done_q, resp_q = true, r end, "/events-quiet")
      local opened = vim.wait(3000, function()
        local sel = Session.get_selected()
        return sel and sel.stream and sel.stream.state == "open" and Session.is_showing_response()
      end, 10)
      local live_q = Session.get_selected()
      local first_line = opened and vim.api.nvim_buf_get_lines(Session.state.bufnr, 0, 1, false)[1]
      require("nuntio").cancel()
      assert_true(vim.wait(3000, function() return done_q end, 10), "quiet stream cancelled")
      assert_true(opened, "quiet stream opened before first event")
      assert_eq(first_line, "Waiting for events…")
      assert_eq(resp_q.id, live_q.id)
      assert_eq(resp_q.stream.state, "cancelled")

      -- 2. Stream stays open past cfg.timeout and retains received events on cancellation without satisfying dependencies
      local cfg = Config.get()
      local prev_timeout = cfg.timeout
      cfg.timeout = 400
      local done_c, ok_c, resp_c
      local ctx_c = run_native_sse(function(ok, r) done_c, ok_c, resp_c = true, ok, r end, "/events")
      local saw_first = vim.wait(3000, function()
        local sel = Session.get_selected()
        if not (sel and sel.stream and sel.stream.state == "open" and Session.is_showing_response()) then
          return false
        end
        local lines = vim.api.nvim_buf_get_lines(Session.state.bufnr, 0, -1, false)
        return vim.tbl_contains(lines, "data: first")
      end, 10)
      local still_open = not vim.wait(500, function() return done_c end, 10)
      require("nuntio").cancel()
      assert_true(vim.wait(3000, function() return done_c end, 10))
      cfg.timeout = prev_timeout

      assert_true(saw_first, "saw first event while stream open")
      assert_true(still_open, "stayed open past default timeout")
      assert_eq(ok_c, false)
      assert_eq(resp_c.stream.state, "cancelled")
      assert_eq(resp_c.raw_body, "event: update\r\ndata: first\r\n\r\n")
      assert_nil(RequestVars.resolve("native_feed.response.body.*", nil, ctx_c))

      -- 3. Disconnected stream keeps partial output in history with state="error"
      local done_d, ok_d, resp_d
      local ctx_d = run_native_sse(function(ok, r) done_d, ok_d, resp_d = true, ok, r end, "/events-dropped")
      assert_true(vim.wait(3000, function() return done_d end, 10))
      assert_eq(ok_d, false)
      assert_eq(resp_d.stream.state, "error")
      assert_eq(resp_d.raw_body, "event: update\r\ndata: first\r\n\r\n")
      assert_nil(RequestVars.resolve("native_feed.response.body.*", nil, ctx_d))

      -- 4. Full SSE stream completion satisfies downstream dependency
      local done_f, ok_f, resp_f
      local ctx_f = run_native_sse(function(ok, r) done_f, ok_f, resp_f = true, ok, r end, "/events")
      assert_true(vim.wait(3000, function()
        local sel = Session.get_selected()
        return sel and sel.stream and sel.stream.state == "open"
      end, 10))
      vim.system({ "curl", "-sS", "http://127.0.0.1:19879/release-events" }):wait(2500)
      assert_true(vim.wait(3000, function() return done_f end, 10))
      assert_eq(ok_f, true)
      assert_eq(resp_f.stream.state, "closed")
      assert_eq(resp_f.raw_body, "event: update\r\ndata: first\r\n\r\ndata: second\n\n")
      assert_eq(resp_f.stats.http_code, 200)
      assert_eq(RequestVars.resolve("native_feed.response.body.*", nil, ctx_f), resp_f.raw_body)

      -- 5. Bounded SSE capture retains the latest bytes while preserving total stream.bytes
      local response_cfg = Config.get().ui.response
      local prev_max_size = response_cfg.max_size
      local last_event = "data: second\n\n"
      response_cfg.max_size = #last_event
      local done_b, resp_b
      run_native_sse(function(_, r) done_b, resp_b = true, r end, "/events")
      local completed_b = vim.wait(3000, function() return done_b end, 10)
      response_cfg.max_size = prev_max_size
      assert_true(completed_b)
      assert_eq(resp_b.raw_body, last_event)
      assert_eq(resp_b.stream.bytes, #"event: update\r\ndata: first\r\n\r\n" + #last_event)

      -- 6. Ordinary JSON response to an Accept: text/event-stream request completes as finite response
      local json_blocks, json_vars = Document.parse_document({
        "GET http://127.0.0.1:19879/user",
        "Accept: text/event-stream",
      })
      local done_j, resp_j
      Runner.run_block(json_blocks[1], json_vars, 0, vim.uv.cwd(), nil, function(_, r)
        done_j, resp_j = true, r
      end)
      assert_true(vim.wait(3000, function() return done_j end, 10))
      assert_nil(resp_j.stream)
      assert_eq(resp_j.json.user_id, 42)
      assert_eq(get_curl_calls(), 0)
    end)
  end)

  pcall(function() srv_job:kill("sigterm") end)
end)
