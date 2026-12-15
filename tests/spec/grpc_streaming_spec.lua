local Assertions = require("nuntio.assertions")
local Config = require("nuntio.config")
local Curl = require("nuntio.transport.curl")
local Document = require("nuntio.parser.document")
local Format = require("nuntio.ui.format")
local Highlights = require("nuntio.ui.highlights")
local JsonPath = require("nuntio.parser.jsonpath")
local Native = require("nuntio.transport.native")
local Nuntio = require("nuntio")
local RequestId = require("nuntio.request_id")
local RequestIndex = require("nuntio.parser.request_index")
local RequestVars = require("nuntio.parser.request_vars")
local Runner = require("nuntio.runner")
local Session = require("nuntio.ui.session")
local Store = require("nuntio.store")
local Utils = require("nuntio.utils")
local View = require("nuntio.ui.view")

local function new_http_buf(lines)
  local buf = vim.api.nvim_create_buf(false, true)
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, lines)
  return buf
end

describe("gRPC server-streaming NDJSON parsing, assertions, chaining, and UI presentation", function()
  it("decodes single JSON unchanged and NDJSON streams into arrays for JSONPath and assertions", function()
    -- Single JSON object unchanged
    local single = JsonPath.decode_json_or_ndjson('{"message":"Hello, Ada!"}')
    assert_eq(single.message, "Hello, Ada!")

    -- Multi-line NDJSON decodes into 1-indexed array
    local ndjson = '{"message":"Hello #1, Ada!","requestId":"1"}\n{"message":"Hello #2, Ada!","requestId":"2"}\n{"message":"Hello #3, Ada!","requestId":"3"}\n'
    local arr = JsonPath.decode_json_or_ndjson(ndjson)
    assert_eq(type(arr), "table")
    assert_eq(#arr, 3)
    assert_eq(arr[1].message, "Hello #1, Ada!")
    assert_eq(arr[3].message, "Hello #3, Ada!")

    -- Invalid NDJSON rejected cleanly
    local bad, err = JsonPath.decode_json_or_ndjson('{"ok":1}\nnot-json\n')
    assert_nil(bad)
    assert_eq(err, "invalid")

    -- Assertions work directly against NDJSON server-streaming response
    local resp = {
      protocol = "grpc",
      status = 0,
      grpc_status = 0,
      grpc_status_name = "OK",
      initial_metadata = { { name = "x-stream-initial", value = "started", is_binary = false } },
      trailers = { { name = "x-stream-trailer", value = "done", is_binary = false } },
      headers = { ["x-stream-initial"] = "started", ["x-stream-trailer"] = "done" },
      body = ndjson,
      raw_body = ndjson,
      json = arr,
      time = 12,
      stream = { state = "closed", kind = "grpc", bytes = #ndjson, messages = 3 },
    }
    local sum = Assertions.run({
      "status == OK",
      "header x-stream-initial == started",
      "header x-stream-trailer == done",
      'body $[0].message == "Hello #1, Ada!"',
      'body $[2].message == "Hello #3, Ada!"',
    }, resp)
    assert_eq(sum.failed, 0, vim.inspect(sum.results))
    assert_eq(sum.passed, 5)
  end)

  it("extracts chained values from server-streaming NDJSON bodies and trailers", function()
    Store.clear_history()
    local buf = new_http_buf({
      "### Stream",
      "# @name stream_hello",
      "GRPC localhost:50051/nuntio.test.v1.EchoService/ServerStream",
      "",
      '{"name":"Ada"}',
    })
    local blocks = Document.parse_document(vim.api.nvim_buf_get_lines(buf, 0, -1, false))
    local source_key, source_filepath, source_rel_path = RequestId.source_for_buffer(buf)
    local source_ctx = { source_key = source_key, filepath = source_filepath, rel_path = source_rel_path }
    local request_ctx = {
      index = RequestIndex.build(blocks, source_key),
      all_blocks = blocks,
      bufnr = buf,
      source = source_ctx,
    }
    local req_ref = RequestId.from_block(blocks[1], buf, blocks, blocks[1].url, source_ctx)
    local ndjson = '{"message":"Hello #1, Ada!"}\n{"message":"Hello #2, Ada!"}\n'
    Store.add_response({
      id = Store.next_id(),
      name = "stream_hello",
      protocol = "grpc",
      method = "GRPC",
      url = blocks[1].url,
      status = 0,
      grpc_status = 0,
      grpc_status_name = "OK",
      initial_metadata = {},
      trailers = { { name = "x-stream-trailer", value = "done", is_binary = false } },
      headers = { ["x-stream-trailer"] = "done" },
      body = ndjson,
      raw_body = ndjson,
      json = JsonPath.decode_json_or_ndjson(ndjson),
      stream = { state = "closed", kind = "grpc", bytes = #ndjson, messages = 2 },
      request_ref = req_ref,
    })

    assert_eq(RequestVars.resolve("stream_hello.response.body.$[1].message", nil, request_ctx), "Hello #2, Ada!")
    assert_eq(RequestVars.resolve("stream_hello.response.headers.x-stream-trailer", nil, request_ctx), "done")
    assert_eq(RequestVars.resolve("stream_hello.response.status", nil, request_ctx), "OK")
    vim.api.nvim_buf_delete(buf, { force = true })
  end)

  it("formats open, closed, cancelled, and interrupted gRPC streams cleanly in UI helpers", function()
    local open_resp = {
      id = 9001,
      protocol = "grpc",
      method = "GRPC",
      url = "localhost:50051/nuntio.test.v1.EchoService/ServerStream",
      status = nil,
      grpc_status = nil,
      grpc_status_name = "STREAMING",
      body = "",
      raw_body = "",
      headers = {},
      stream = { state = "open", kind = "grpc", bytes = 0, messages = 0 },
      time = 5,
    }
    assert_eq(Format.format_status(open_resp, false), "gRPC STREAMING")
    assert_eq(Highlights.get_response_status_hl(open_resp), "NuntioStatus1xx")

    local cancelled_resp = vim.tbl_extend("force", open_resp, {
      grpc_status_name = "CANCELLED",
      stream = { state = "cancelled", kind = "grpc", bytes = 32, messages = 1 },
      body = '{"message":"Hello #1"}\n',
      raw_body = '{"message":"Hello #1"}\n',
    })
    assert_eq(Format.format_status(cancelled_resp, false), "gRPC CANCELLED")
    assert_eq(Highlights.get_response_status_hl(cancelled_resp), "NuntioStatusError")

    local interrupted_resp = vim.tbl_extend("force", open_resp, {
      grpc_status_name = "INTERRUPTED",
      stream = { state = "error", kind = "grpc", bytes = 0, messages = 0 },
    })
    assert_eq(Format.format_status(interrupted_resp, false), "gRPC INTERRUPTED")

    -- Render into the response view and verify buffer content & json filetype
    Store.clear_history()
    Store.add_response(open_resp)
    Session.set_active_view("body")
    View.select_response(open_resp, { open = false, force = true })
    local buf = Session.state.bufnr
    assert_true(buf and vim.api.nvim_buf_is_valid(buf))
    local open_lines = vim.api.nvim_buf_get_lines(buf, 0, -1, false)
    assert_true(table.concat(open_lines, "\n"):find("Waiting for gRPC stream messages", 1, true) ~= nil)

    local closed_resp = vim.tbl_extend("force", open_resp, {
      status = 0,
      grpc_status = 0,
      grpc_status_name = "OK",
      body = '{"message":"Hello #1"}\n{"message":"Hello #2"}\n',
      raw_body = '{"message":"Hello #1"}\n{"message":"Hello #2"}\n',
      stream = { state = "closed", kind = "grpc", bytes = 46, messages = 2 },
    })
    View.on_stream_updated(closed_resp)
    local closed_lines = vim.api.nvim_buf_get_lines(buf, 0, -1, false)
    assert_eq(#closed_lines, 2)
    assert_eq(vim.api.nvim_get_option_value("filetype", { buf = buf }), "json")
    View.close()
    Config.setup({})
  end)

  it("handles mocked v2 streaming headers, live incremental chunks, trailers, and cancel", function()
    if vim.fn.executable("python3") ~= 1 or vim.fn.has("win32") == 1 then
      return
    end
    local tmp_dir = vim.fn.tempname()
    vim.fn.mkdir(tmp_dir, "p")

    local mock_bin = tmp_dir .. "/mock_grpc_stream"
    Utils.write_file(mock_bin, table.concat({
      "#!/usr/bin/env python3",
      "import base64, json, sys, time",
      "raw = sys.stdin.read()",
      "req = json.loads(raw)",
      "assert req['version'] == 2 and req['protocol'] == 'grpc'",
      "def emit(obj):",
      "    sys.stdout.write(json.dumps(obj) + '\\n')",
      "    sys.stdout.flush()",
      "emit({",
      "    'version': 2, 'protocol': 'grpc', 'type': 'headers', 'streaming': True,",
      "    'http_status': 200, 'http_version': 'HTTP/2',",
      "    'initial_metadata': [{'name': 'x-stream-initial', 'value': 'started'}]",
      "})",
      "m1 = b'{\"message\":\"Hello #1\"}\\n'",
      "m2 = b'{\"message\":\"Hello #2\"}\\n'",
      "emit({'version': 2, 'protocol': 'grpc', 'type': 'chunk', 'encoding': 'base64', 'data': base64.b64encode(m1).decode()})",
      "time.sleep(0.08)",
      "emit({'version': 2, 'protocol': 'grpc', 'type': 'chunk', 'encoding': 'base64', 'data': base64.b64encode(m2).decode()})",
      "emit({",
      "    'version': 2, 'protocol': 'grpc', 'type': 'end', 'state': 'closed',",
      "    'grpc_status': 0, 'grpc_status_name': 'OK', 'grpc_message': '',",
      "    'trailers': [{'name': 'x-stream-trailer', 'value': 'done'}],",
      "    'messages': 2, 'body_bytes': len(m1) + len(m2),",
      "    'timing': {'headers_ms': 2, 'total_ms': 90}",
      "})",
    }, "\n") .. "\n")
    vim.fn.setfperm(mock_bin, "rwxr-xr-x")

    Config.setup({ transport = "native", native_path = mock_bin })
    local stream_updates = {}
    local done, res, err_msg
    Native.execute({
      protocol = "grpc",
      method = "GRPC",
      url = "localhost:50051/nuntio.test.v1.EchoService/ServerStream",
      grpc_target = {
        authority = "localhost:50051",
        security = "plaintext",
        service = "nuntio.test.v1.EchoService",
        method = "ServerStream",
      },
      headers = {},
      metadata_entries = {},
      body = '{"name":"Mock"}',
      metadata = {},
    }, function(r, e)
      done, res, err_msg = true, r, e
    end, function(live)
      stream_updates[#stream_updates + 1] = live
    end)

    assert_true(vim.wait(3000, function() return done end, 15), "mocked v2 stream completed")
    Config.setup({})
    vim.fn.delete(tmp_dir, "rf")

    assert_nil(err_msg)
    assert_not_nil(res)
    assert_true(#stream_updates >= 1, "expected at least one live on_stream update")
    assert_eq(stream_updates[1].stream.kind, "grpc")
    assert_eq(stream_updates[1].stream.state, "open")
    assert_eq(res.grpc_status, 0)
    assert_eq(res.grpc_status_name, "OK")
    assert_eq(res.stream.state, "closed")
    assert_eq(res.stream.kind, "grpc")
    assert_eq(res.stream.messages, 2)
    assert_eq(res.headers["x-stream-trailer"], "done")
    assert_true(res.body:find("Hello #2", 1, true) ~= nil)
  end)
end)

describe("gRPC server-streaming live native integration", function()
  local native_bin = vim.env.NUNTIO_NATIVE_BIN
  local grpc_server_bin = vim.env.NUNTIO_GRPC_TEST_SERVER
  if not native_bin or native_bin == "" or vim.fn.executable(native_bin) ~= 1 then
    return
  end
  if not grpc_server_bin or grpc_server_bin == "" or vim.fn.executable(grpc_server_bin) ~= 1 then
    return
  end

  local server_port = nil
  local stdout_buf = ""
  local srv_job = vim.system({ grpc_server_bin }, {
    text = true,
    stdout = function(_, chunk)
      if not chunk then return end
      stdout_buf = stdout_buf .. chunk
      local p = stdout_buf:match("GRPC_TEST_SERVER_PORT=(%d+)")
      if p then
        server_port = tonumber(p)
      end
    end,
  })
  local ready = vim.wait(5000, function() return server_port ~= nil end, 10)
  if not ready then
    pcall(function() srv_job:kill("sigterm") end)
    error("grpc_test_server failed to report readiness port")
  end

  local grpc_host = "127.0.0.1:" .. tostring(server_port)

  local function with_live_native(fn)
    Config.setup({
      transport = "native",
      native_path = native_bin,
      auto_run_dependencies = true,
      ui = { auto_open = false },
    })
    local orig_curl = Curl.execute
    local curl_calls = 0
    Curl.execute = function() curl_calls = curl_calls + 1; return 0 end
    local ok, err = pcall(fn, function() return curl_calls end)
    Curl.execute = orig_curl
    Config.setup({})
    if not ok then error(err, 0) end
  end

  it("streams multi-message, empty, partial error, chained, and mid-stream cancelled RPCs live", function()
    with_live_native(function(get_curl_calls)
      Store.clear_history()
      local buf = new_http_buf({
        "@grpc_host = " .. grpc_host,
        "",
        "### 1. Multi-message ServerStream",
        "# @name stream_hello",
        "# @assert status == OK",
        "# @assert header x-stream-initial == started",
        "# @assert header x-stream-trailer == done",
        "# @assert header x-shared-meta == from-trailer",
        '# @assert body $[0].message == "Hello #1, Neovim!"',
        '# @assert body $[2].message == "Hello #3, Neovim!"',
        "GRPC {{grpc_host}}/nuntio.test.v1.EchoService/ServerStream",
        "x-request-id: nvim-stream",
        "",
        '{"name":"Neovim"}',
        "",
        "### 2. Chained unary from server stream",
        "# @name after_stream",
        "# @assert status == OK",
        '# @assert body $.message == "Hello, Hello #2, Neovim!!"',
        "GRPC {{grpc_host}}/nuntio.test.v1.EchoService/SayHello",
        "x-from-stream: {{stream_hello.response.headers.x-stream-trailer}}",
        "",
        '{"name":"{{stream_hello.response.body.$[1].message}}"}',
        "",
        "### 3. Empty OK stream",
        "# @name empty_stream",
        "# @assert status == OK",
        "# @assert header x-stream-count == 0",
        "GRPC {{grpc_host}}/nuntio.test.v1.EchoService/ServerStream",
        "",
        '{"name":"__empty__"}',
        "",
        "### 4. Partial messages + non-OK status",
        "# @name partial_err",
        "# @assert status == RESOURCE_EXHAUSTED",
        "# @assert header x-stream-error == quota",
        '# @assert body $[0].message == "Hello #1, partial!"',
        '# @assert body $[1].message == "Hello #2, partial!"',
        "GRPC {{grpc_host}}/nuntio.test.v1.EchoService/ServerStream",
        "",
        '{"name":"__fail_after_2__"}',
        "",
        "### 5. Slow stream for mid-stream cancel",
        "# @name slow_stream",
        "GRPC {{grpc_host}}/nuntio.test.v1.EchoService/ServerStream",
        "",
        '{"name":"__slow__"}',
      })
      local blocks, doc_vars = Document.parse_document(vim.api.nvim_buf_get_lines(buf, 0, -1, false))

      -- 1 & 2. Run chained block: auto-runs stream_hello first, then after_stream
      local done1, ok1, resp1
      Runner.run_block(blocks[2], doc_vars, buf, vim.uv.cwd(), nil, function(ok, resp)
        done1, ok1, resp1 = true, ok, resp
      end, blocks)
      assert_true(vim.wait(5000, function() return done1 end, 20), "chained server-stream completed")
      assert_eq(ok1, true)
      assert_not_nil(resp1)
      assert_eq(resp1.json.message, "Hello, Hello #2, Neovim!!")
      assert_eq(resp1.assertions.failed, 0)

      -- 3. Empty OK stream
      local done2, ok2, resp2
      Runner.run_block(blocks[3], doc_vars, buf, vim.uv.cwd(), nil, function(ok, resp)
        done2, ok2, resp2 = true, ok, resp
      end, blocks)
      assert_true(vim.wait(5000, function() return done2 end, 20), "empty stream completed")
      assert_eq(ok2, true)
      assert_eq(resp2.grpc_status, 0)
      assert_eq(resp2.body, "")
      assert_eq(resp2.stream.kind, "grpc")
      assert_eq(resp2.stream.state, "closed")
      assert_eq(resp2.stream.messages, 0)
      assert_eq(resp2.assertions.failed, 0)

      -- 4. Partial messages + RESOURCE_EXHAUSTED terminal status
      local done3, ok3, resp3
      Runner.run_block(blocks[4], doc_vars, buf, vim.uv.cwd(), nil, function(ok, resp)
        done3, ok3, resp3 = true, ok, resp
      end, blocks)
      assert_true(vim.wait(5000, function() return done3 end, 20), "partial error stream completed")
      assert_eq(ok3, true)
      assert_eq(resp3.grpc_status, 8)
      assert_eq(resp3.grpc_status_name, "RESOURCE_EXHAUSTED")
      assert_eq(resp3.stream.messages, 2)
      assert_eq(resp3.assertions.failed, 0)
      assert_eq(resp3.assertions.passed, 4)

      -- 5. Live slow stream: receive at least 1 message live, then cancel mid-stream and preserve partial body!
      local live_seen = 0
      local done4, ok4, resp4
      Native.execute({
        protocol = "grpc",
        method = "GRPC",
        url = grpc_host .. "/nuntio.test.v1.EchoService/ServerStream",
        grpc_target = {
          authority = grpc_host,
          security = "plaintext",
          service = "nuntio.test.v1.EchoService",
          method = "ServerStream",
        },
        headers = {},
        metadata_entries = {},
        body = '{"name":"__slow__"}',
        metadata = {},
      }, function(r, err)
        done4, ok4, resp4 = true, err == nil, r
      end, function(live)
        if live.stream and (live.stream.messages or 0) >= 1 then
          live_seen = live.stream.messages
        end
      end)
      assert_true(vim.wait(3000, function() return live_seen >= 1 end, 15), "received live message #1 from slow stream")
      Nuntio.cancel()
      assert_true(vim.wait(3000, function() return done4 end, 15), "cancelled slow stream promptly")
      assert_eq(ok4, true)
      assert_not_nil(resp4)
      assert_eq(resp4.stream.kind, "grpc")
      assert_eq(resp4.stream.state, "cancelled")
      assert_true(resp4.stream.messages >= 1)
      assert_true(resp4.body:find("Hello #1, slow!", 1, true) ~= nil)

      assert_eq(get_curl_calls(), 0, "curl must never be invoked for gRPC")
      vim.api.nvim_buf_delete(buf, { force = true })
    end)
  end)

  pcall(function() srv_job:kill("sigterm") end)
end)
