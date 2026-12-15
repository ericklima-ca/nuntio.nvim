local Assertions = require("nuntio.assertions")
local CodeActions = require("nuntio.lsp.code_actions")
local Completion = require("nuntio.lsp.completion")
local Config = require("nuntio.config")
local Curl = require("nuntio.transport.curl")
local Diagnostics = require("nuntio.lsp.diagnostics")
local Document = require("nuntio.parser.document")
local Format = require("nuntio.ui.format")
local Grpc = require("nuntio.grpc")
local Health = require("nuntio.health")
local Highlights = require("nuntio.ui.highlights")
local History = require("nuntio.ui.history")
local Inlay = require("nuntio.ui.inlay")
local Load = require("nuntio.load")
local Native = require("nuntio.transport.native")
local Nuntio = require("nuntio")
local Request = require("nuntio.request")
local RequestIndex = require("nuntio.parser.request_index")
local RequestVars = require("nuntio.parser.request_vars")
local Runner = require("nuntio.runner")
local Sensitive = require("nuntio.sensitive")
local Session = require("nuntio.ui.session")
local Store = require("nuntio.store")
local Transport = require("nuntio.transport")
local Utils = require("nuntio.utils")
local View = require("nuntio.ui.view")
local Winbar = require("nuntio.ui.winbar")

local function new_http_buf(lines)
  local buf = vim.api.nvim_create_buf(false, true)
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, lines)
  vim.bo[buf].filetype = "http"
  return buf
end

describe("gRPC parsing, target validation, and resolution parity", function()
  it("parses all supported gRPC target forms and normalizes authority", function()
    local t1, err1 = Grpc.parse_target("localhost:50051/helloworld.Greeter/SayHello")
    assert_nil(err1)
    assert_eq(t1.authority, "localhost:50051")
    assert_eq(t1.security, "plaintext")
    assert_eq(t1.service, "helloworld.Greeter")
    assert_eq(t1.method, "SayHello")

    local t2, err2 = Grpc.parse_target("grpc://LOCALHOST/helloworld.Greeter/SayHello")
    assert_nil(err2)
    assert_eq(t2.authority, "localhost:80")
    assert_eq(t2.security, "plaintext")

    local t3, err3 = Grpc.parse_target("grpcs://api.Example.com/helloworld.Greeter/SayHello")
    assert_nil(err3)
    assert_eq(t3.authority, "api.example.com:443")
    assert_eq(t3.security, "tls")

    local t4, err4 = Grpc.parse_target("[::1]:50051/Greeter/SayHello")
    assert_nil(err4)
    assert_eq(t4.authority, "[::1]:50051")
    assert_eq(t4.security, "plaintext")
    assert_eq(t4.service, "Greeter")
    assert_eq(t4.method, "SayHello")

    local t5, err5 = Grpc.parse_target("grpcs://[2001:db8::1]/Greeter/SayHello")
    assert_nil(err5)
    assert_eq(t5.authority, "[2001:db8::1]:443")
    assert_eq(t5.security, "tls")
  end)

  it("rejects all invalid gRPC targets without leaking embedded credentials", function()
    local bad_targets = {
      "",
      "/helloworld.Greeter/SayHello",
      "grpc:///helloworld.Greeter/SayHello",
      ":50051/helloworld.Greeter/SayHello",
      "localhost/helloworld.Greeter/SayHello",
      "[::1]/helloworld.Greeter/SayHello",
      "localhost:0/helloworld.Greeter/SayHello",
      "localhost:70000/helloworld.Greeter/SayHello",
      "localhost:abc/helloworld.Greeter/SayHello",
      "localhost:/helloworld.Greeter/SayHello",
      "http://localhost:50051/helloworld.Greeter/SayHello",
      "https://localhost:443/helloworld.Greeter/SayHello",
      "://localhost:50051/helloworld.Greeter/SayHello",
      "localhost:50051",
      "localhost:50051/",
      "localhost:50051/helloworld.Greeter",
      "localhost:50051/helloworld.Greeter/",
      "localhost:50051//SayHello",
      "localhost:50051/helloworld.Greeter/SayHello/",
      "localhost:50051/helloworld.Greeter/SayHello/extra",
      "localhost:50051/helloworld.Greeter/SayHello?foo=bar",
      "localhost:50051/helloworld.Greeter/SayHello#frag",
      "localhost:50051/123.Greeter/SayHello",
      "localhost:50051/pkg..Greeter/SayHello",
      "localhost:50051/.Greeter/SayHello",
      "localhost:50051/Greeter./SayHello",
      "localhost:50051/my-pkg.Greeter/SayHello",
      "localhost:50051/helloworld.Greeter/Say-Hello",
      "localhost:50051/helloworld.Greeter/pkg.SayHello",
      "[::1/helloworld.Greeter/SayHello",
      "[not-ipv6]:50051/helloworld.Greeter/SayHello",
      "::1:50051/helloworld.Greeter/SayHello",
    }
    for _, raw in ipairs(bad_targets) do
      local target, err = Grpc.parse_target(raw)
      assert_nil(target, "expected rejection for: " .. raw)
      assert_not_nil(err, "expected error message for: " .. raw)
    end

    local _, cred_err = Grpc.parse_target("grpcs://alice:sentinel-pass-77@api.example.com/pkg.Svc/Call")
    assert_not_nil(cred_err)
    assert_nil(cred_err:find("alice", 1, true))
    assert_nil(cred_err:find("sentinel-pass-77", 1, true))
  end)

  it("supports phase-1 template target validation", function()
    local ok1 = Grpc.validate_target_template("{{endpoint}}/{{service}}/{{method}}")
    assert_true(ok1)
    local ok2 = Grpc.validate_target_template("grpcs://{{host}}/pkg.Svc/Call")
    assert_true(ok2)
    local ok3 = Grpc.validate_target_template("http://{{host}}/pkg.Svc/Call")
    assert_eq(ok3, false)
    local ok4 = Grpc.validate_target_template("{{host}}/pkg.Svc/Call?x=1")
    assert_eq(ok4, false)
  end)

  it("validates metadata keys, ASCII values, and binary -bin base64 values", function()
    local e1, err1 = Grpc.validate_metadata_entry("Authorization", "Bearer tok")
    assert_nil(err1)
    assert_eq(e1.name, "authorization")
    assert_eq(e1.value, "Bearer tok")
    assert_eq(e1.is_binary, false)

    local e2, err2 = Grpc.validate_metadata_entry("X-Payload-Bin", "aGVsbG8")
    assert_nil(err2)
    assert_eq(e2.name, "x-payload-bin")
    assert_eq(e2.value, "aGVsbG8=")
    assert_eq(e2.is_binary, true)

    for _, reserved in ipairs({ "content-type", "te", "grpc-timeout", ":authority", "host" }) do
      local entry, err = Grpc.validate_metadata_entry(reserved, "x")
      assert_nil(entry, "expected reserved rejection for " .. reserved)
      assert_not_nil(err)
    end

    local _, bad_bin_err = Grpc.validate_metadata_entry("x-sec-bin", "!!!sentinel-bad-b64!!!")
    assert_not_nil(bad_bin_err)
    assert_nil(bad_bin_err:find("sentinel-bad-b64", 1, true))
  end)

  it("parses GRPC blocks, resolves variables, preserves repeated metadata, and defaults empty body to {}", function()
    local lines = {
      "@grpc_host = localhost:50051",
      "@token = sentinel-lua-tok",
      "",
      "### Shared",
      "x-shared: from-shared",
      "x-tag: s1",
      "",
      "### Say hello",
      "# @name hello",
      "# @assert status == OK",
      "GRPC {{grpc_host}}/helloworld.Greeter/SayHello",
      "authorization: Bearer {{token}}",
      "x-tag: one",
      "X-Tag: two",
      "x-bin-bin: AQID",
      "",
    }
    local blocks, doc_vars = Document.parse_document(lines)
    assert_eq(#blocks, 2)
    local shared = Document.find_shared_block(blocks)
    local blk = blocks[2]
    assert_eq(blk.protocol, "grpc")
    assert_eq(blk.method, "GRPC")
    assert_eq(#blk.headers_list, 4)

    local resolved = Request.resolve(blk, doc_vars, ".", nil, shared, {
      env = { vars = {}, default_headers = {} },
    })
    local valid, errs = Request.validate_resolved(resolved)
    assert_true(valid, "expected valid resolved gRPC request, got: " .. vim.inspect(errs))
    assert_eq(resolved.protocol, "grpc")
    assert_eq(resolved.body, "{}")
    assert_eq(resolved.grpc_target.authority, "localhost:50051")
    assert_eq(resolved.grpc_target.security, "plaintext")
    assert_eq(resolved.grpc_target.service, "helloworld.Greeter")
    assert_eq(resolved.grpc_target.method, "SayHello")
    assert_eq(#resolved.metadata_entries, 5)
    assert_eq(resolved.metadata_entries[1].name, "x-shared")
    assert_eq(resolved.metadata_entries[3].name, "x-tag")
    assert_eq(resolved.metadata_entries[3].value, "one")
    assert_eq(resolved.metadata_entries[4].name, "x-tag")
    assert_eq(resolved.metadata_entries[4].value, "two")
    assert_eq(resolved.metadata_entries[5].name, "x-bin-bin")
    assert_eq(resolved.metadata_entries[5].value, "AQID")
    -- No Content-Type inferred on gRPC
    assert_nil(resolved.headers["Content-Type"])
    assert_nil(resolved.headers["content-type"])
  end)

  it("rejects HTTP version suffixes, reserved metadata, and inherited HTTP directives on GRPC blocks", function()
    local lines = {
      "### Shared",
      "# @cookie-jar ./test.jar",
      "",
      "### Bad gRPC",
      "GRPC localhost:50051/pkg.Svc/Call HTTP/2",
      ":authority: evil.com",
      "content-type: application/grpc",
      "",
      "{not-json",
    }
    local blocks, doc_vars = Document.parse_document(lines)
    local shared = Document.find_shared_block(blocks)
    local resolved = Request.resolve(blocks[2], doc_vars, ".", nil, shared, {
      env = { vars = {}, default_headers = {} },
    })
    local valid, errs = Request.validate_resolved(resolved)
    assert_eq(valid, false)
    assert_true(#errs >= 4)
  end)
end)

describe("gRPC LSP diagnostics, completion, and code actions", function()
  it("diagnoses invalid literal targets, metadata, directives, and gRPC status assertions without network calls", function()
    local buf = new_http_buf({
      "### Shared",
      "# @cookie-jar ./cookies.jar",
      "",
      "### Bad literal target and directives",
      "# @curl-insecure",
      "# @assert status >= OK",
      "# @assert status == BOGUS_STATUS",
      "GRPC http://localhost:50051/pkg.Svc/Call HTTP/2",
      "content-type: application/grpc",
      "x-bad-bin: not-valid-base64!!!",
      "",
      "{}",
    })

    Diagnostics.check(buf)
    local diags = vim.diagnostic.get(buf)
    local msgs = {}
    for _, d in ipairs(diags) do
      msgs[#msgs + 1] = d.message
    end
    local combined = table.concat(msgs, "\n")

    assert_true(combined:find("HTTP version suffix", 1, true) ~= nil, combined)
    assert_true(combined:find("unsupported scheme", 1, true) ~= nil, combined)
    assert_true(combined:find("# @curl-insecure", 1, true) ~= nil, combined)
    assert_true(combined:find("# @cookie-jar", 1, true) ~= nil, combined)
    assert_true(combined:find("content-type", 1, true) ~= nil, combined)
    assert_true(combined:find("x-bad-bin", 1, true) ~= nil, combined)
    assert_true(combined:find("symbolic name 'OK'", 1, true) ~= nil, combined)
    assert_true(combined:find("BOGUS_STATUS", 1, true) ~= nil, combined)
    -- Must never complain about missing HTTP Content-Type on a GRPC JSON body
    assert_nil(combined:find("JSON body without a Content-Type", 1, true))

    vim.api.nvim_buf_delete(buf, { force = true })
  end)

  it("allows valid variable-based gRPC targets and repeated metadata without false diagnostics", function()
    local buf = new_http_buf({
      "@endpoint = localhost:50051",
      "@service = helloworld.Greeter",
      "@method = SayHello",
      "",
      "### Valid templated gRPC",
      "# @name hello",
      "# @assert status == OK",
      "# @assert status == 0",
      "GRPC {{endpoint}}/{{service}}/{{method}}",
      "authorization: Bearer {{$uuid}}",
      "x-tag: one",
      "x-tag: two",
      "x-bin-bin: AQID",
      "",
      '{"name": "Ada"}',
    })

    Diagnostics.check(buf)
    local diags = vim.diagnostic.get(buf)
    assert_eq(#diags, 0, "expected zero diagnostics, got: " .. vim.inspect(diags))

    vim.api.nvim_buf_delete(buf, { force = true })
  end)

  it("offers GRPC method completion and valid req:grpc snippet, and hides Copy as cURL code action", function()
    local buf = new_http_buf({
      "### New block",
      "",
      "### Existing gRPC",
      "GRPC localhost:50051/pkg.Svc/Call",
      "",
      "{}",
    })

    local result = Completion.get_completions(buf, 1, 0)
    local by_label = {}
    for _, item in ipairs(result.items or {}) do
      by_label[item.label] = item
    end
    assert_not_nil(by_label["GRPC"], "GRPC must be offered in method completion")
    assert_eq(by_label["GRPC"].insertText, "GRPC ")
    assert_not_nil(by_label["req:grpc"], "req:grpc snippet must be offered")
    assert_eq(by_label["req:grpc"].insertTextFormat, 2)
    assert_true(by_label["req:grpc"].insertText:find("GRPC ", 1, true) ~= nil)
    assert_true(by_label["req:grpc"].insertText:find("# @assert status == OK", 1, true) ~= nil)

    local actions = CodeActions.get_code_actions(buf, 3)
    for _, act in ipairs(actions) do
      assert_nil(act.title:find("Copy as cURL", 1, true), "gRPC block must not offer Copy as cURL action")
    end

    vim.api.nvim_buf_delete(buf, { force = true })
  end)
end)

describe("gRPC assertions and redaction", function()
  local function make_grpc_resp(overrides)
    local base = {
      protocol = "grpc",
      method = "GRPC",
      url = "localhost:50051/helloworld.Greeter/SayHello",
      status = 0,
      status_text = "OK",
      grpc_status = 0,
      grpc_status_name = "OK",
      grpc_message = "",
      initial_metadata = {
        { name = "x-request-id", value = "req-1", is_binary = false },
        { name = "x-shared", value = "from-initial", is_binary = false },
        { name = "x-multi", value = "first", is_binary = false },
        { name = "x-multi", value = "second", is_binary = false },
        { name = "x-trace-bin", value = "AQID", is_binary = true },
        { name = "authorization", value = "Bearer sentinel-resp-secret-42", is_binary = false },
      },
      trailers = {
        { name = "x-shared", value = "from-trailer", is_binary = false },
        { name = "x-trailer-only", value = "done", is_binary = false },
      },
      body = '{"message":"Hello, Ada","items":[{"id":"u-1"}]}',
      raw_body = '{"message":"Hello, Ada","items":[{"id":"u-1"}]}',
      json = { message = "Hello, Ada", items = { { id = "u-1" } } },
      time = 42,
      secret_values = { "sentinel-secret-xyz", "sentinel-resp-secret-42" },
    }
    base.headers = Grpc.build_effective_headers(base.initial_metadata, base.trailers)
    return vim.tbl_extend("force", base, overrides or {})
  end

  it("evaluates named/numeric gRPC status, metadata+trailers, binary metadata, body, and duration assertions", function()
    local resp = make_grpc_resp()
    local summary = Assertions.run({
      "status == OK",
      "status != NOT_FOUND",
      "status == 0",
      "status <= 0",
      "header x-request-id exists",
      "header x-shared == from-trailer",
      "header x-multi == second",
      "header x-trailer-only == done",
      "header X-Trace-Bin == AQID",
      'body $.message == "Hello, Ada"',
      "body $.items[0].id exists",
      "duration < 500",
    }, resp)

    assert_eq(summary.failed, 0, "all assertions should pass: " .. vim.inspect(summary.results))
    assert_eq(summary.passed, 12)
  end)

  it("evaluates non-OK gRPC status assertions and empty body semantics", function()
    local resp = make_grpc_resp({
      status = 5,
      status_text = "NOT_FOUND",
      grpc_status = 5,
      grpc_status_name = "NOT_FOUND",
      grpc_message = "user 42 not found",
      body = "",
      raw_body = "",
    })
    resp.json = nil

    local summary = Assertions.run({
      "status == NOT_FOUND",
      "status != OK",
      "status == 5",
      "status >= 5",
      "body $.message !exists",
      "body $.message exists",
      "status >= NOT_FOUND",
    }, resp)

    assert_eq(summary.results[1].ok, true)
    assert_eq(summary.results[2].ok, true)
    assert_eq(summary.results[3].ok, true)
    assert_eq(summary.results[4].ok, true)
    assert_eq(summary.results[5].ok, true)
    assert_eq(summary.results[6].ok, false)
    assert_eq(summary.results[7].ok, false)
    assert_true(summary.results[7].message:find("symbolic name 'NOT_FOUND'", 1, true) ~= nil)
  end)

  it("redacts non-JWT sentinel secrets in assertion failures, metadata display, and gRPC status messages", function()
    local sentinel = "super-unique-non-jwt-sentinel-98765"
    local bin_secret_b64 = vim.base64.encode(sentinel)
    local resp = make_grpc_resp({
      grpc_message = "\27[31mfailed with " .. sentinel .. "\27[0m\r\nnext line",
      initial_metadata = {
        { name = "authorization", value = "Token " .. sentinel, is_binary = false },
        { name = "x-custom-bin", value = bin_secret_b64, is_binary = true },
        { name = "x-safe", value = "visible-value", is_binary = false },
      },
      trailers = {},
      body = '{"api_key":"' .. sentinel .. '","other":"' .. sentinel .. '"}',
      raw_body = '{"api_key":"' .. sentinel .. '","other":"' .. sentinel .. '"}',
      json = { api_key = sentinel, other = sentinel },
      secret_values = { sentinel },
    })

    -- Raw headers formatted for UI must redact authorization, binary secret, and ANSI/secret in grpc_message
    local formatted_headers = Grpc.format_raw_headers(resp, true)
    assert_nil(formatted_headers:find(sentinel, 1, true), "sentinel leaked in formatted headers: " .. formatted_headers)
    assert_nil(formatted_headers:find(bin_secret_b64, 1, true), "base64 sentinel leaked in formatted headers")
    assert_nil(formatted_headers:find("\27", 1, true), "ANSI escape leaked in gRPC message")
    assert_true(formatted_headers:find("visible-value", 1, true) ~= nil)

    -- Assertion failure output must never leak sentinel in expr, actual, expected, or message
    local summary = Assertions.run({
      'header authorization == "wrong"',
      'body $.api_key == "expected-secret"',
      'body $.other == "other-expected"',
    }, resp)
    assert_eq(summary.failed, 3)
    local dumped = vim.json.encode(summary)
    assert_nil(dumped:find(sentinel, 1, true), "sentinel leaked in assertion output: " .. dumped)
    assert_nil(dumped:find("expected-secret", 1, true), "sensitive expected value leaked in assertion output")

    -- Neutral `-bin` metadata carrying credentials or comma-coalesced secrets must be redacted
    -- even when no explicit secret list is supplied
    local b64_bearer = vim.base64.encode("Bearer hidden-token-99")
    assert_eq(Sensitive.redact_metadata_value("x-custom-bin", b64_bearer, nil), "<redacted>")
    assert_eq(
      Sensitive.redact_metadata_value("x-custom-bin", "AQID, " .. bin_secret_b64, { sentinel }),
      "<redacted>"
    )

    -- ST-terminated and BEL-terminated OSC sequences must be stripped completely
    local osc_msg = "bad \27]0;evil-title\7hdr \27]8;;https://evil.example\27\\click\27]8;;\27\\"
    assert_eq(Sensitive.sanitize_grpc_message(osc_msg, { sentinel }), "bad hdr click")
  end)
end)

describe("gRPC transport selection, copy-as-curl, and load rejection", function()
  it("rejects GRPC on curl transport without silently switching to native", function()
    Config.setup({ transport = "curl" })
    local native_calls = 0
    local orig_native = Native.execute
    Native.execute = function() native_calls = native_calls + 1; return 0 end

    local done, got_res, got_err
    Transport.execute({
      protocol = "grpc",
      method = "GRPC",
      url = "localhost:50051/helloworld.Greeter/SayHello",
      grpc_target = { authority = "localhost:50051", security = "plaintext", service = "helloworld.Greeter", method = "SayHello" },
      headers = {},
      body = "{}",
      metadata = {},
    }, function(res, err)
      done, got_res, got_err = true, res, err
    end)

    assert_true(vim.wait(1000, function() return done end, 10))
    Native.execute = orig_native
    Config.setup({})

    assert_nil(got_res)
    assert_eq(got_err, 'gRPC requires transport = "native" and the nuntio binary.')
    assert_eq(native_calls, 0, "must not silently switch transport to native")
  end)

  it("rejects curl.execute directly on GRPC requests", function()
    local done, got_res, got_err
    Curl.execute({
      protocol = "grpc",
      method = "GRPC",
      url = "localhost:50051/helloworld.Greeter/SayHello",
      headers = {},
      body = "{}",
      metadata = {},
    }, function(res, err)
      done, got_res, got_err = true, res, err
    end)
    assert_true(vim.wait(1000, function() return done end, 10))
    assert_nil(got_res)
    assert_eq(got_err, 'gRPC requires transport = "native" and the nuntio binary.')
  end)

  it("rejects Copy as cURL for gRPC requests in both document and response view", function()
    local notifications = {}
    local orig_notify = vim.notify
    vim.notify = function(msg) notifications[#notifications + 1] = tostring(msg) end

    local buf = new_http_buf({
      "### Say hello",
      "GRPC localhost:50051/helloworld.Greeter/SayHello",
      "",
      '{"name": "Ada"}',
    })
    local prev_buf = vim.api.nvim_get_current_buf()
    vim.api.nvim_set_current_buf(buf)
    vim.api.nvim_win_set_cursor(0, { 2, 0 })
    Nuntio.copy_as_curl()
    vim.api.nvim_set_current_buf(prev_buf)
    vim.api.nvim_buf_delete(buf, { force = true })

    Store.clear_history()
    local resp = {
      id = "grpc_copy_test",
      protocol = "grpc",
      method = "GRPC",
      url = "localhost:50051/helloworld.Greeter/SayHello",
      status = 0,
      grpc_status = 0,
      grpc_status_name = "OK",
      headers = {},
      raw_headers = "gRPC OK (0)",
      body = "{}",
      raw_body = "{}",
      time = 10,
      timestamp = os.time(),
    }
    Store.add_response(resp)
    Session.select(resp)
    View.copy_as_curl()

    vim.notify = orig_notify
    assert_eq(notifications[1], "Copy as curl is not available for gRPC requests.")
    assert_eq(notifications[2], "Copy as curl is not available for gRPC requests.")
  end)

  it("rejects GRPC requests in load testing (direct and scenario)", function()
    local blocks, doc_vars, plans = Document.parse_document({
      "### Say hello",
      "# @name hello",
      "GRPC localhost:50051/helloworld.Greeter/SayHello",
      "",
      "{}",
      "",
      "### Scenario",
      "# @scenario grpc_flow",
      "# @steps hello",
    })
    local s1, err1 = Load.start({
      block = blocks[1],
      blocks = blocks,
      plans = plans,
      doc_vars = doc_vars,
      bufnr = 0,
      buffer_dir = ".",
    })
    assert_nil(s1)
    assert_true(err1 and err1:find("not supported for gRPC", 1, true) ~= nil, tostring(err1))

    local s2, err2 = Load.start({
      block = plans[1],
      blocks = blocks,
      plans = plans,
      doc_vars = doc_vars,
      bufnr = 0,
      buffer_dir = ".",
    })
    assert_nil(s2)
    assert_true(err2 and err2:find("not supported for gRPC", 1, true) ~= nil, tostring(err2))
  end)
end)

describe("gRPC native stdio v2 payloads, record handling, and compatibility", function()
  it("builds strict v2 payloads for gRPC while keeping HTTP v1 payloads unchanged", function()
    local http_payload = Native.build_payload({
      protocol = "http",
      method = "POST",
      url = "https://example.com/items",
      headers = { ["Content-Type"] = "application/json" },
      body = '{"ok":true}',
      metadata = {},
    }, 5000, true)
    assert_eq(http_payload.version, 1)
    assert_nil(http_payload.protocol)
    assert_eq(http_payload.method, "POST")
    assert_eq(http_payload.url, "https://example.com/items")
    assert_eq(http_payload.explicit_timeout, true)

    local grpc_payload = Native.build_payload({
      protocol = "grpc",
      method = "GRPC",
      url = "grpcs://api.example.com:443/helloworld.Greeter/SayHello",
      grpc_target = {
        authority = "api.example.com:443",
        security = "tls",
        service = "helloworld.Greeter",
        method = "SayHello",
      },
      metadata_entries = {
        { name = "x-tag", value = "one", is_binary = false },
        { name = "x-tag", value = "two", is_binary = false },
        { name = "x-bin-bin", value = "AQID", is_binary = true },
      },
      headers = {},
      body = '{"name":"Ada"}',
      metadata = {},
    }, 15000, false)
    assert_eq(grpc_payload.version, 2)
    assert_eq(grpc_payload.protocol, "grpc")
    assert_nil(grpc_payload.explicit_timeout)
    assert_eq(grpc_payload.target.authority, "api.example.com:443")
    assert_eq(grpc_payload.target.security, "tls")
    assert_eq(grpc_payload.target.service, "helloworld.Greeter")
    assert_eq(grpc_payload.target.method, "SayHello")
    assert_eq(#grpc_payload.metadata, 3)
    assert_eq(grpc_payload.metadata[1].name, "x-tag")
    assert_nil(grpc_payload.metadata[1].encoding)
    assert_eq(grpc_payload.metadata[2].value, "two")
    assert_eq(grpc_payload.metadata[3].name, "x-bin-bin")
    assert_eq(grpc_payload.metadata[3].encoding, "base64")
    assert_eq(grpc_payload.body.encoding, "base64")
    assert_eq(vim.base64.decode(grpc_payload.body.data), '{"name":"Ada"}')
    assert_eq(grpc_payload.timeout_ms, 15000)
  end)

  it("handles mocked v2 OK, non-OK, old-binary, feature-disabled, and mismatched-version records", function()
    if vim.fn.executable("python3") ~= 1 or vim.fn.has("win32") == 1 then
      return
    end
    local tmp_dir = vim.fn.tempname()
    vim.fn.mkdir(tmp_dir, "p")

    local function write_mock(name, lines)
      local path = tmp_dir .. "/" .. name
      Utils.write_file(path, table.concat(lines, "\n") .. "\n")
      vim.fn.setfperm(path, "rwxr-xr-x")
      return path
    end

    local grpc_req = {
      protocol = "grpc",
      method = "GRPC",
      url = "localhost:50051/helloworld.Greeter/SayHello",
      grpc_target = {
        authority = "localhost:50051",
        security = "plaintext",
        service = "helloworld.Greeter",
        method = "SayHello",
      },
      metadata_entries = {},
      headers = {},
      body = '{"name":"Ada"}',
      metadata = {},
      secret_values = { "sentinel-v2-secret" },
    }

    -- 1. Successful v2 response with initial metadata, chunk, and trailers
    local ok_bin = write_mock("mock_v2_ok", {
      "#!/usr/bin/env python3",
      "import sys, json",
      "req = json.loads(sys.stdin.read())",
      'assert req["version"] == 2 and req["protocol"] == "grpc"',
      'print(\'{"version":2,"protocol":"grpc","type":"headers","http_status":200,"http_version":"HTTP/2","initial_metadata":[{"name":"x-meta","value":"init"},{"name":"x-multi","value":"a"},{"name":"x-multi","value":"b"},{"name":"x-bin-bin","value":"AQID","encoding":"base64"}]}\', flush=True)',
      'print(\'{"version":2,"protocol":"grpc","type":"chunk","encoding":"base64","data":"eyJtZXNzYWdlIjoiSGVsbG8sIEFkYSJ9"}\', flush=True)',
      'print(\'{"version":2,"protocol":"grpc","type":"end","state":"closed","grpc_status":0,"grpc_status_name":"OK","grpc_message":"","trailers":[{"name":"x-meta","value":"trailer-wins"}],"body_bytes":24,"timing":{"headers_ms":5,"total_ms":12}}\', flush=True)',
    })
    Config.setup({ transport = "native", native_path = ok_bin })
    local done1, res1, err1
    Native.execute(grpc_req, function(r, e) done1, res1, err1 = true, r, e end)
    assert_true(vim.wait(2000, function() return done1 end, 10))
    assert_nil(err1)
    assert_not_nil(res1)
    assert_eq(res1.protocol, "grpc")
    assert_eq(res1.grpc_status, 0)
    assert_eq(res1.grpc_status_name, "OK")
    assert_eq(res1.http_status, 200)
    assert_eq(res1.http_version, "HTTP/2")
    assert_eq(res1.body, '{"message":"Hello, Ada"}')
    assert_eq(#res1.initial_metadata, 4)
    assert_eq(#res1.trailers, 1)
    assert_eq(Grpc.lookup_metadata(res1, "x-meta"), "trailer-wins")
    assert_eq(Grpc.lookup_metadata(res1, "x-multi"), "b")
    assert_eq(Grpc.lookup_metadata(res1, "x-bin-bin"), "AQID")
    assert_nil(res1.raw_headers:find("^HTTP/"))
    assert_true(res1.raw_headers:find("gRPC OK (0)", 1, true) ~= nil)

    -- 2. Completed non-OK v2 response (NOT a transport error!)
    local not_found_bin = write_mock("mock_v2_not_found", {
      "#!/usr/bin/env python3",
      "import sys",
      "sys.stdin.read()",
      'print(\'{"version":2,"protocol":"grpc","type":"headers","http_status":200,"http_version":"HTTP/2","initial_metadata":[]}\', flush=True)',
      'print(\'{"version":2,"protocol":"grpc","type":"end","state":"closed","grpc_status":5,"grpc_status_name":"NOT_FOUND","grpc_message":"item missing for sentinel-v2-secret","trailers":[{"name":"x-err","value":"404"}],"body_bytes":0,"timing":{"headers_ms":3,"total_ms":6}}\', flush=True)',
    })
    Config.setup({ transport = "native", native_path = not_found_bin })
    local done2, res2, err2
    Native.execute(grpc_req, function(r, e) done2, res2, err2 = true, r, e end)
    assert_true(vim.wait(2000, function() return done2 end, 10))
    assert_nil(err2)
    assert_not_nil(res2)
    assert_eq(res2.grpc_status, 5)
    assert_eq(res2.grpc_status_name, "NOT_FOUND")
    assert_eq(res2.body, "")
    assert_nil(res2.grpc_message:find("sentinel-v2-secret", 1, true))
    assert_true(res2.grpc_message:find("<redacted>", 1, true) ~= nil)

    -- 3. Old v1-only binary returning legacy v1 unsupported_protocol_version
    local old_bin = write_mock("mock_old_v1", {
      "#!/usr/bin/env python3",
      "import sys",
      "sys.stdin.read()",
      'print(\'{"version":1,"type":"end","state":"error","code":"unsupported_protocol_version","message":"unsupported version 2","body_bytes":0}\', flush=True)',
    })
    Config.setup({ transport = "native", native_path = old_bin })
    local done3, res3, err3
    Native.execute(grpc_req, function(r, e) done3, res3, err3 = true, r, e end)
    assert_true(vim.wait(2000, function() return done3 end, 10))
    assert_nil(res3)
    assert_eq(err3, "Update the nuntio binary to use gRPC.")

    -- 4. Feature-disabled binary returning v2 feature_unavailable
    local no_grpc_bin = write_mock("mock_no_grpc", {
      "#!/usr/bin/env python3",
      "import sys",
      "sys.stdin.read()",
      'print(\'{"version":2,"protocol":"grpc","type":"end","state":"error","code":"feature_unavailable","message":"gRPC support is not compiled into this nuntio binary","body_bytes":0}\', flush=True)',
    })
    Config.setup({ transport = "native", native_path = no_grpc_bin })
    local done4, res4, err4
    Native.execute(grpc_req, function(r, e) done4, res4, err4 = true, r, e end)
    assert_true(vim.wait(2000, function() return done4 end, 10))
    assert_nil(res4)
    assert_true(err4 and err4:find("not compiled", 1, true) ~= nil, tostring(err4))

    -- 5. Unexpected protocol version (v1 non-legacy headers on a v2 request MUST be rejected)
    local bad_v1_bin = write_mock("mock_bad_v1_headers", {
      "#!/usr/bin/env python3",
      "import sys",
      "sys.stdin.read()",
      'print(\'{"version":1,"type":"headers","status":200,"http_version":"HTTP/1.1","headers":[]}\', flush=True)',
    })
    Config.setup({ transport = "native", native_path = bad_v1_bin })
    local done5, res5, err5
    Native.execute(grpc_req, function(r, e) done5, res5, err5 = true, r, e end)
    assert_true(vim.wait(2000, function() return done5 end, 10))
    assert_nil(res5)
    assert_true(err5 and err5:find("expected 2", 1, true) ~= nil, tostring(err5))

    Config.setup({})
    vim.fn.delete(tmp_dir, "rf")
  end)
end)

describe("gRPC response presentation, chaining, and health checks", function()
  it("renders gRPC status, sanitized message, metadata/trailers, assertion badges, and history cleanly", function()
    Highlights.setup()
    local resp = {
      id = "grpc_ui_1",
      name = "hello",
      protocol = "grpc",
      method = "GRPC",
      url = "localhost:50051/helloworld.Greeter/SayHello",
      status = 5,
      status_text = "NOT_FOUND",
      grpc_status = 5,
      grpc_status_name = "NOT_FOUND",
      grpc_message = "resource not found",
      http_status = 200,
      http_version = "HTTP/2",
      initial_metadata = {
        { name = "x-trace", value = "abc", is_binary = false },
        { name = "authorization", value = "Bearer supersecret", is_binary = false },
      },
      trailers = {
        { name = "x-reason", value = "missing_id", is_binary = false },
      },
      headers = { ["x-trace"] = "abc", ["x-reason"] = "missing_id" },
      body = "",
      raw_body = "",
      time = 15,
      timestamp = os.time(),
      assertions = {
        total = 1,
        passed = 1,
        failed = 0,
        results = { { expr = "status == NOT_FOUND", ok = true, actual = '"NOT_FOUND"', expected = '"NOT_FOUND"' } },
      },
    }
    resp.raw_headers = Grpc.format_raw_headers(resp, true)

    assert_eq(Format.format_status(resp, false), "gRPC NOT_FOUND (5)")
    assert_eq(Highlights.get_response_status_hl(resp), "NuntioStatusError")
    assert_eq(Highlights.get_response_status_hl({ protocol = "grpc", grpc_status = 0 }), "NuntioStatus2xx")

    local wb = Winbar.render("body", resp, 120)
    assert_true(wb:find("gRPC NOT_FOUND (5)", 1, true) ~= nil, wb)
    assert_true(wb:find("1/1", 1, true) ~= nil, wb)

    local hist_line = History.format_item(resp, 1, true)
    assert_true(hist_line:find("gRPC NOT_FOUND (5)", 1, true) ~= nil, hist_line)
    assert_true(hist_line:find("GRPC", 1, true) ~= nil, hist_line)

    local ok_resp = vim.tbl_extend("force", resp, {
      id = "grpc_ui_2",
      status = 0,
      status_text = "OK",
      grpc_status = 0,
      grpc_status_name = "OK",
      grpc_message = "",
      body = '{"message":"Hello"}',
      raw_body = '{"message":"Hello"}',
    })
    local ok_hist = History.format_item(ok_resp, 2, false)
    assert_true(ok_hist:find("gRPC OK (0)", 1, true) ~= nil, ok_hist)
    assert_nil(ok_hist:find("ERR", 1, true), "gRPC OK (0) must not display as ERR")

    -- Verify Inlay extmark displays gRPC status + assertion badge
    local buf = new_http_buf({ "### Hello", "GRPC localhost:50051/helloworld.Greeter/SayHello" })
    Inlay.set_done(buf, 1, resp.status, resp.time, resp.assertions, resp)
    local marks = vim.api.nvim_buf_get_extmarks(buf, vim.api.nvim_get_namespaces().nuntio_inlay, 0, -1, { details = true })
    assert_eq(#marks, 1)
    local virt_parts = {}
    for _, chunk in ipairs(marks[1][4].virt_text or {}) do
      virt_parts[#virt_parts + 1] = chunk[1]
    end
    local inlay_text = table.concat(virt_parts)
    assert_true(inlay_text:find("gRPC NOT_FOUND (5)", 1, true) ~= nil, inlay_text)
    assert_true(inlay_text:find("1/1", 1, true) ~= nil, inlay_text)
    vim.api.nvim_buf_delete(buf, { force = true })

    -- Verify View renders Headers tab without synthetic HTTP status line and redacts sensitive metadata
    Store.clear_history()
    Store.add_response(resp)
    Session.set_active_view("headers")
    View.select_response(resp, { open = false, force = true })
    local header_lines = vim.api.nvim_buf_get_lines(Session.state.bufnr, 0, -1, false)
    local header_text = table.concat(header_lines, "\n")
    assert_true(header_text:find("gRPC NOT_FOUND (5)", 1, true) ~= nil, header_text)
    assert_true(header_text:find("Message: resource not found", 1, true) ~= nil, header_text)
    assert_true(header_text:find("Initial Metadata:", 1, true) ~= nil, header_text)
    assert_true(header_text:find("Trailers:", 1, true) ~= nil, header_text)
    assert_nil(header_text:find("supersecret", 1, true), "sensitive response metadata must be redacted in UI")
    assert_nil(header_text:find("^HTTP/"))
  end)

  it("chains HTTP -> gRPC -> HTTP -> gRPC and enforces protocol-aware prerequisite rules", function()
    Store.clear_history()
    Config.setup({ transport = "native", auto_run_dependencies = true })
    local orig_exec = Native.execute
    local calls = {}

    Native.execute = function(req, on_complete)
      calls[#calls + 1] = req
      vim.schedule(function()
        if req.name == "login" then
          on_complete({
            protocol = "http",
            status = 200,
            status_text = "OK",
            http_version = "HTTP/1.1",
            headers = { ["content-type"] = "application/json" },
            raw_headers = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\r\n",
            cookies = {},
            body = '{"token":"tok-from-http"}',
            stats = { http_code = 200, size_download = 25 },
            verbose = "",
            duration_ms = 5,
            temp_files = {},
          }, nil)
        elseif req.name == "grpc_user" then
          on_complete({
            protocol = "grpc",
            status = 0,
            status_text = "OK",
            grpc_status = 0,
            grpc_status_name = "OK",
            grpc_message = "",
            initial_metadata = { { name = "x-trace", value = "init-val", is_binary = false } },
            trailers = { { name = "x-trace", value = "trailer-trace-99", is_binary = false } },
            headers = { ["x-trace"] = "trailer-trace-99" },
            raw_headers = "gRPC OK (0)",
            cookies = {},
            body = '{"userId":"u-77"}',
            stats = { grpc_status = 0, size_download = 17 },
            verbose = "",
            duration_ms = 7,
            temp_files = {},
          }, nil)
        elseif req.name == "http_orders" then
          on_complete({
            protocol = "http",
            status = 200,
            status_text = "OK",
            http_version = "HTTP/1.1",
            headers = { ["content-type"] = "application/json" },
            raw_headers = "HTTP/1.1 200 OK\r\n\r\n",
            cookies = {},
            body = '{"orderId":"ord-55"}',
            stats = { http_code = 200, size_download = 20 },
            verbose = "",
            duration_ms = 4,
            temp_files = {},
          }, nil)
        elseif req.name == "grpc_fail_no_assert" or req.name == "grpc_fail_with_assert" then
          on_complete({
            protocol = "grpc",
            status = 5,
            status_text = "NOT_FOUND",
            grpc_status = 5,
            grpc_status_name = "NOT_FOUND",
            grpc_message = "missing",
            initial_metadata = {},
            trailers = {},
            headers = {},
            raw_headers = "gRPC NOT_FOUND (5)",
            cookies = {},
            body = "",
            stats = { grpc_status = 5, size_download = 0 },
            verbose = "",
            duration_ms = 3,
            temp_files = {},
          }, nil)
        else
          on_complete({
            protocol = "grpc",
            status = 0,
            status_text = "OK",
            grpc_status = 0,
            grpc_status_name = "OK",
            grpc_message = "",
            initial_metadata = {},
            trailers = {},
            headers = {},
            raw_headers = "gRPC OK (0)",
            cookies = {},
            body = '{"confirmed":true}',
            stats = { grpc_status = 0, size_download = 18 },
            verbose = "",
            duration_ms = 4,
            temp_files = {},
          }, nil)
        end
      end)
      return #calls
    end

    local buf = new_http_buf({
      "### Login",
      "# @name login",
      "POST http://127.0.0.1:8080/login",
      "",
      "{}",
      "",
      "### Fetch user via gRPC",
      "# @name grpc_user",
      "GRPC localhost:50051/example.UserService/GetUser",
      "authorization: Bearer {{login.response.body.$.token}}",
      "",
      "{}",
      "",
      "### Fetch orders via HTTP",
      "# @name http_orders",
      "GET http://127.0.0.1:8080/users/{{grpc_user.response.body.$.userId}}/orders",
      "X-Trace: {{grpc_user.response.headers.x-trace}}",
      "",
      "### Confirm via gRPC",
      "# @name grpc_confirm",
      "GRPC localhost:50051/example.OrderService/Confirm",
      "",
      '{"orderId":"{{http_orders.response.body.$.orderId}}","status":"{{grpc_user.response.status}}"}',
    })
    local blocks, doc_vars = Document.parse_document(vim.api.nvim_buf_get_lines(buf, 0, -1, false))

    local done, ok_chain, final_resp
    Runner.run_block(blocks[4], doc_vars, buf, ".", nil, function(ok, resp)
      done, ok_chain, final_resp = true, ok, resp
    end, blocks)
    assert_true(vim.wait(2000, function() return done end, 10))
    assert_eq(ok_chain, true)
    assert_eq(#calls, 4)
    assert_eq(calls[2].headers["authorization"], "Bearer tok-from-http")
    assert_eq(calls[3].url, "http://127.0.0.1:8080/users/u-77/orders")
    assert_eq(calls[3].headers["X-Trace"], "trailer-trace-99")
    assert_eq(calls[4].body, '{"orderId":"ord-55","status":"OK"}')
    assert_eq(final_resp.grpc_status, 0)
    vim.api.nvim_buf_delete(buf, { force = true })

    -- Non-OK gRPC prereq WITHOUT assertions must abort the chain
    Store.clear_history()
    calls = {}
    local buf_fail = new_http_buf({
      "### Failing gRPC prereq",
      "# @name grpc_fail_no_assert",
      "GRPC localhost:50051/example.UserService/GetUser",
      "",
      "{}",
      "",
      "### Dependent",
      "GRPC localhost:50051/example.UserService/Followup",
      "",
      '{"prev":"{{grpc_fail_no_assert.response.status}}"}',
    })
    local fb, fvars = Document.parse_document(vim.api.nvim_buf_get_lines(buf_fail, 0, -1, false))
    local done_f, ok_f
    Runner.run_block(fb[2], fvars, buf_fail, ".", nil, function(ok) done_f, ok_f = true, ok end, fb)
    assert_true(vim.wait(2000, function() return done_f end, 10))
    assert_eq(ok_f, false, "non-OK gRPC prereq without assertions must fail chain")
    assert_eq(#calls, 1, "dependent request must not execute")
    vim.api.nvim_buf_delete(buf_fail, { force = true })

    -- Non-OK gRPC prereq WITH passing assertion must allow the chain to proceed
    Store.clear_history()
    calls = {}
    local buf_ok = new_http_buf({
      "### Expected NOT_FOUND prereq",
      "# @name grpc_fail_with_assert",
      "# @assert status == NOT_FOUND",
      "GRPC localhost:50051/example.UserService/GetUser",
      "",
      "{}",
      "",
      "### Dependent",
      "GRPC localhost:50051/example.UserService/Followup",
      "",
      '{"prev":"{{grpc_fail_with_assert.response.status}}"}',
    })
    local ob, ovars = Document.parse_document(vim.api.nvim_buf_get_lines(buf_ok, 0, -1, false))
    local done_o, ok_o
    Runner.run_block(ob[2], ovars, buf_ok, ".", nil, function(ok) done_o, ok_o = true, ok end, ob)
    assert_true(vim.wait(2000, function() return done_o end, 10))
    assert_eq(ok_o, true, "non-OK gRPC prereq with passing assertion must succeed chain")
    assert_eq(#calls, 2)
    assert_eq(calls[2].body, '{"prev":"NOT_FOUND"}')
    vim.api.nvim_buf_delete(buf_ok, { force = true })

    Native.execute = orig_exec
    Config.setup({})
  end)

  it("reports binary capabilities and transport compatibility in :checkhealth without failing HTTP on missing gRPC", function()
    if vim.fn.executable("python3") ~= 1 or vim.fn.has("win32") == 1 then
      return
    end
    local tmp_dir = vim.fn.tempname()
    vim.fn.mkdir(tmp_dir, "p")

    local function write_bin(name, lines)
      local path = tmp_dir .. "/" .. name
      Utils.write_file(path, table.concat(lines, "\n") .. "\n")
      vim.fn.setfperm(path, "rwxr-xr-x")
      return path
    end

    local full_bin = write_bin("nuntio_full", {
      "#!/usr/bin/env python3",
      "import sys",
      'if "--version" in sys.argv: print("nuntio 1.4.0")',
      'elif "capabilities" in sys.argv: print(\'{"protocols":["http","grpc"],"stdio_versions":[1,2],"features":{"grpc":{"unary":true,"reflection":true,"streaming":false}}}\')',
    })
    local http_only_bin = write_bin("nuntio_http_only", {
      "#!/usr/bin/env python3",
      "import sys",
      'if "--version" in sys.argv: print("nuntio 1.4.0")',
      'elif "capabilities" in sys.argv: print(\'{"protocols":["http"],"stdio_versions":[1],"features":{"grpc":{"unary":false,"reflection":false,"streaming":false}}}\')',
    })
    local old_bin = write_bin("nuntio_old", {
      "#!/usr/bin/env python3",
      "import sys",
      'if "--version" in sys.argv: print("nuntio 1.3.0")',
      "else: sys.exit(2)",
    })

    local function capture_health(opts)
      Config.setup(opts)
      local logs = { ok = {}, info = {}, warn = {}, error = {} }
      local orig = {
        start = vim.health.start,
        ok = vim.health.ok,
        info = vim.health.info,
        warn = vim.health.warn,
        error = vim.health.error,
      }
      vim.health.start = function() end
      vim.health.ok = function(m) logs.ok[#logs.ok + 1] = tostring(m) end
      vim.health.info = function(m) logs.info[#logs.info + 1] = tostring(m) end
      vim.health.warn = function(m) logs.warn[#logs.warn + 1] = tostring(m) end
      vim.health.error = function(m) logs.error[#logs.error + 1] = tostring(m) end
      local ok, err = pcall(Health.check)
      vim.health.start, vim.health.ok, vim.health.info, vim.health.warn, vim.health.error =
        orig.start, orig.ok, orig.info, orig.warn, orig.error
      Config.setup({})
      if not ok then error(err, 0) end
      return logs
    end

    local h1 = capture_health({ transport = "native", native_path = full_bin })
    local ok1 = table.concat(h1.ok, "\n")
    assert_true(ok1:find("capability discovery supported", 1, true) ~= nil, ok1)
    assert_true(ok1:find("gRPC unary execution compiled in", 1, true) ~= nil, ok1)
    assert_true(ok1:find("permits gRPC execution", 1, true) ~= nil, ok1)
    assert_eq(#h1.error, 0)

    local h2 = capture_health({ transport = "curl", native_path = http_only_bin })
    local info2 = table.concat(h2.info, "\n")
    assert_true(info2:find("compiled without gRPC", 1, true) ~= nil, info2)
    assert_eq(#h2.error, 0, "HTTP-only binary must not be reported as an error")

    local h3 = capture_health({ transport = "curl", native_path = old_bin })
    local info3 = table.concat(h3.info, "\n")
    assert_true(info3:find("update the nuntio binary to use gRPC", 1, true) ~= nil, info3)
    assert_eq(#h3.error, 0, "older binary must continue working for HTTP without error")

    vim.fn.delete(tmp_dir, "rf")
  end)
end)

describe("gRPC local .proto and protoset schema support", function()
  it("resolves # @proto, # @proto-import, and # @protoset with Shared inheritance and mixed HTTP parity", function()
    local tmp_dir = vim.fn.tempname()
    vim.fn.mkdir(tmp_dir .. "/protos", "p")
    local lines = {
      "@proto_dir = ./protos",
      "",
      "### Shared",
      "# @proto {{proto_dir}}/common.proto",
      "# @proto-import {{proto_dir}}",
      "",
      "### 1. Mixed HTTP block ignores Shared @proto",
      "# @name login",
      "POST https://example.com/login",
      "",
      "{}",
      "",
      "### 2. GRPC block inherits Shared and adds block @proto + @protoset",
      "# @name hello",
      "# @proto ./echo.proto",
      "# @protoset ./extra.pb",
      "GRPC localhost:50051/pkg.Svc/SayHello",
      "",
      "{}",
      "",
      "### 3. Direct @proto on HTTP fails",
      "# @proto ./bad.proto",
      "GET https://example.com/bad",
      "",
      "### 4. Direct @proto-import without @proto fails",
      "# @proto-import ./protos",
      "GRPC localhost:50051/pkg.Svc/NoProto",
    }
    local blocks, doc_vars = Document.parse_document(lines)
    local shared = Document.find_shared_block(blocks)
    local runnable = {}
    for _, b in ipairs(blocks) do
      if not b.is_shared then runnable[#runnable + 1] = b end
    end

    -- Mixed HTTP block resolves cleanly with zero schema errors
    local r_http = Request.resolve(runnable[1], doc_vars, tmp_dir, 0, shared)
    assert_eq(r_http.protocol, "http")
    assert_eq(#(r_http.validation_errors or {}), 0)
    assert_nil(r_http.grpc_schema)

    -- GRPC block merges shared + block paths normalized relative to buffer_dir
    local r_grpc = Request.resolve(runnable[2], doc_vars, tmp_dir, 0, shared)
    assert_eq(r_grpc.protocol, "grpc")
    assert_eq(#(r_grpc.validation_errors or {}), 0)
    assert_not_nil(r_grpc.grpc_schema)
    assert_eq(#r_grpc.grpc_schema.proto_files, 2)
    assert_eq(r_grpc.grpc_schema.proto_files[1], vim.fs.normalize(tmp_dir .. "/protos/common.proto"))
    assert_eq(r_grpc.grpc_schema.proto_files[2], vim.fs.normalize(tmp_dir .. "/echo.proto"))
    assert_eq(#r_grpc.grpc_schema.import_paths, 1)
    assert_eq(r_grpc.grpc_schema.import_paths[1], vim.fs.normalize(tmp_dir .. "/protos"))
    assert_eq(#r_grpc.grpc_schema.protoset_files, 1)
    assert_eq(r_grpc.grpc_schema.protoset_files[1], vim.fs.normalize(tmp_dir .. "/extra.pb"))

    -- Direct @proto on HTTP fails cleanly
    local r_bad_http = Request.resolve(runnable[3], doc_vars, tmp_dir, 0, nil)
    assert_true(#(r_bad_http.validation_errors or {}) >= 1)
    assert_true(r_bad_http.validation_errors[1].message:find("gRPC-only", 1, true) ~= nil)

    -- Direct @proto-import without any @proto fails cleanly
    local r_bad_imp = Request.resolve(runnable[4], doc_vars, tmp_dir, 0, nil)
    assert_true(#(r_bad_imp.validation_errors or {}) >= 1)
    assert_true(r_bad_imp.validation_errors[1].message:find("# @proto", 1, true) ~= nil)

    -- Direct @proto + @proto-import + @protoset WITHOUT a ### Shared block (nil shared_block)
    local standalone_blocks, standalone_vars = Document.parse_document({
      "### Standalone local proto",
      "# @proto ./echo.proto",
      "# @proto-import ./protos",
      "# @protoset ./extra.pb",
      "GRPC localhost:50051/pkg.Svc/SayHello",
      "",
      "{}",
      "",
      "### Standalone unsupported directive without Shared",
      "# @no-cookie-jar",
      "GRPC localhost:50051/pkg.Svc/BadDir",
    })
    local r_standalone = Request.resolve(standalone_blocks[1], standalone_vars, tmp_dir, 0, nil)
    assert_eq(#(r_standalone.validation_errors or {}), 0)
    assert_not_nil(r_standalone.grpc_schema)
    assert_eq(#r_standalone.grpc_schema.proto_files, 1)
    assert_eq(r_standalone.grpc_schema.proto_files[1], vim.fs.normalize(tmp_dir .. "/echo.proto"))
    assert_eq(#r_standalone.grpc_schema.import_paths, 1)
    assert_eq(r_standalone.grpc_schema.import_paths[1], vim.fs.normalize(tmp_dir .. "/protos"))
    assert_eq(#r_standalone.grpc_schema.protoset_files, 1)
    assert_eq(r_standalone.grpc_schema.protoset_files[1], vim.fs.normalize(tmp_dir .. "/extra.pb"))

    local r_bad_dir = Request.resolve(standalone_blocks[2], standalone_vars, tmp_dir, 0, nil)
    assert_true(#(r_bad_dir.validation_errors or {}) >= 1)
    assert_true(r_bad_dir.validation_errors[1].message:find("no-cookie-jar", 1, true) ~= nil)

    vim.fn.delete(tmp_dir, "rf")
  end)

  it("emits schema in stdio v2 payloads only when configured and maps legacy binary schema errors", function()
    local no_schema_payload = Native.build_payload({
      protocol = "grpc",
      method = "GRPC",
      url = "localhost:50051/pkg.Svc/Call",
      grpc_target = { authority = "localhost:50051", security = "plaintext", service = "pkg.Svc", method = "Call" },
      headers = {},
      body = "{}",
      metadata = {},
    }, 5000, false)
    assert_nil(no_schema_payload.schema, "schema field must be omitted when no local schema is set")

    local schema_payload = Native.build_payload({
      protocol = "grpc",
      method = "GRPC",
      url = "localhost:50051/pkg.Svc/Call",
      grpc_target = { authority = "localhost:50051", security = "plaintext", service = "pkg.Svc", method = "Call" },
      grpc_schema = {
        proto_files = { "/tmp/echo.proto" },
        import_paths = { "/tmp/proto" },
        protoset_files = { "/tmp/extra.pb" },
      },
      headers = {},
      body = "{}",
      metadata = {},
    }, 5000, false)
    assert_not_nil(schema_payload.schema)
    assert_eq(schema_payload.schema.proto_files[1], "/tmp/echo.proto")
    assert_eq(schema_payload.schema.import_paths[1], "/tmp/proto")
    assert_eq(schema_payload.schema.protoset_files[1], "/tmp/extra.pb")

    -- Simulate an older v2 binary rejecting unknown field `schema`
    local tmp_dir = vim.fn.tempname()
    vim.fn.mkdir(tmp_dir, "p")
    local legacy_v2_bin = tmp_dir .. "/legacy_v2"
    vim.fn.writefile({
      "#!/usr/bin/env python3",
      "import sys",
      "sys.stdin.read()",
      'print(\'{"version":2,"protocol":"grpc","type":"end","state":"error","code":"invalid_request","message":"invalid v2 gRPC request: unknown field `schema`, expected one of `version`, `protocol`, `target`, `metadata`, `body`, `timeout_ms`","body_bytes":0}\', flush=True)',
    }, legacy_v2_bin)
    vim.fn.setfperm(legacy_v2_bin, "rwxr-xr-x")

    Config.setup({ transport = "native", native_path = legacy_v2_bin })
    local done, res, err
    Native.execute({
      protocol = "grpc",
      method = "GRPC",
      url = "localhost:50051/pkg.Svc/Call",
      grpc_target = { authority = "localhost:50051", security = "plaintext", service = "pkg.Svc", method = "Call" },
      grpc_schema = { proto_files = { "/tmp/echo.proto" }, import_paths = {}, protoset_files = {} },
      headers = {},
      body = "{}",
      metadata = {},
    }, function(r, e) done, res, err = true, r, e end)
    assert_true(vim.wait(2000, function() return done end, 10))
    Config.setup({})
    vim.fn.delete(tmp_dir, "rf")
    assert_nil(res)
    assert_eq(err, "Update the nuntio binary to use local # @proto / # @protoset schemas.")
  end)

  it("provides LSP diagnostics and directive completions for @proto, @proto-import, and @protoset", function()
    local tmp_dir = vim.fn.tempname()
    vim.fn.mkdir(tmp_dir .. "/protos", "p")
    vim.fn.writefile({ 'syntax = "proto3";' }, tmp_dir .. "/protos/valid.proto")
    vim.fn.writefile({ "x" }, tmp_dir .. "/protos/valid.pb")

    local buf = vim.api.nvim_create_buf(true, false)
    vim.api.nvim_buf_set_name(buf, tmp_dir .. "/test.http")
    vim.bo[buf].filetype = "http"
    vim.api.nvim_buf_set_lines(buf, 0, -1, false, {
      "### Valid local proto",
      "# @proto ./protos/valid.proto",
      "# @proto-import ./protos",
      "# @protoset ./protos/valid.pb",
      "# @proto {{dynamic_proto}}",
      "GRPC localhost:50051/pkg.Svc/Call",
      "",
      "### Invalid schema directives",
      "# @proto ./missing.proto",
      "# @proto-import ./protos/valid.proto",
      "# @protoset",
      "GRPC localhost:50051/pkg.Svc/Bad",
      "",
      "### Direct proto on HTTP",
      "# @proto ./protos/valid.proto",
      "GET https://example.com/items",
      "",
      "### Unused proto-import",
      "# @proto-import ./protos",
      "GRPC localhost:50051/pkg.Svc/OnlyImport",
    })
    Diagnostics.check(buf)
    local diags = vim.diagnostic.get(buf)
    local by_line = {}
    for _, d in ipairs(diags) do
      by_line[d.lnum + 1] = by_line[d.lnum + 1] or {}
      by_line[d.lnum + 1][#by_line[d.lnum + 1] + 1] = d
    end

    -- Valid lines (2, 3, 4, 5) produce zero diagnostics
    assert_nil(by_line[2], "valid @proto should have no diagnostic")
    assert_nil(by_line[3], "valid @proto-import should have no diagnostic")
    assert_nil(by_line[4], "valid @protoset should have no diagnostic")
    assert_nil(by_line[5], "templated @proto should have no diagnostic")

    -- Missing file, file-instead-of-directory, empty protoset, HTTP @proto, unused @proto-import flagged
    assert_not_nil(by_line[9])
    assert_eq(by_line[9][1].code, "grpc-missing-schema")
    assert_not_nil(by_line[10])
    assert_eq(by_line[10][1].code, "grpc-invalid-schema")
    assert_not_nil(by_line[11])
    assert_eq(by_line[11][1].code, "grpc-invalid-schema")
    assert_not_nil(by_line[15])
    assert_eq(by_line[15][1].code, "grpc-schema-on-http")
    assert_not_nil(by_line[19])
    assert_eq(by_line[19][1].code, "grpc-unused-proto-import")

    -- Directive completion offers @proto, @proto-import, and @protoset
    local comp_buf = new_http_buf({ "# @pr" })
    local res = Completion.get_completions(comp_buf, 0, 5)
    local labels = {}
    for _, item in ipairs(res.items or {}) do
      labels[item.label] = true
    end
    assert_true(labels["proto"] == true, "completion must include @proto")
    assert_true(labels["proto-import"] == true, "completion must include @proto-import")
    assert_true(labels["protoset"] == true, "completion must include @protoset")

    vim.api.nvim_buf_delete(comp_buf, { force = true })
    vim.api.nvim_buf_delete(buf, { force = true })
    vim.fn.delete(tmp_dir, "rf")
  end)
end)

describe("gRPC syntax highlighting (Tree-sitter extmarks and Vim syntax)", function()
  local Dividers = require("nuntio.ui.dividers")
  local Highlights = require("nuntio.ui.highlights")

  it("applies high-priority Tree-sitter override extmarks for GRPC lines and metadata without bleeding into bodies", function()
    Highlights.setup()
    local method_hl = vim.api.nvim_get_hl(0, { name = "NuntioMethodGrpc", link = false })
    assert_true(method_hl.nocombine == true, "NuntioMethodGrpc must set nocombine to prevent URL underline bleed")
    assert_true(method_hl.bold == true, "NuntioMethodGrpc should be bold")
    assert_nil(method_hl.bg, "NuntioMethodGrpc must stay foreground-only")

    local reset_hl = vim.api.nvim_get_hl(0, { name = "NuntioSyntaxReset", link = false })
    assert_true(reset_hl.nocombine == true, "NuntioSyntaxReset must set nocombine")
    assert_nil(reset_hl.bg, "NuntioSyntaxReset must not force background")

    local var_hl = vim.api.nvim_get_hl(0, { name = "NuntioVariable", link = false })
    assert_true(var_hl.nocombine == true, "NuntioVariable must set nocombine")

    local buf = vim.api.nvim_create_buf(true, false)
    vim.bo[buf].filetype = "http"
    local lines = {
      "@grpc_host = localhost:50051",
      "",
      "### 1. Chained gRPC call",
      "# @name chained_echo",
      "# GRPC comment must not be highlighted as method",
      "GRPC {{grpc_host}}/nuntio.test.v1.EchoService/Echo",
      "x-from-hello: {{hello.response.headers.x-shared-meta}}",
      "custom.trace.id: trace-42",
      "x-payload-bin: aGVsbG8=",
      "",
      "{",
      '  "note": "GRPC inside JSON body"',
      "}",
      "",
      "### 2. Scheme-less IPv6 target",
      "  GRPC [::1]:50051/helloworld.Greeter/SayHello",
      "",
      "GRPC literal line inside body must not highlight as method",
      "",
      "### 3. Plain HTTP request",
      "POST https://example.com/items",
      "",
      "GRPC inside HTTP body must not highlight as method",
    }
    vim.api.nvim_buf_set_lines(buf, 0, -1, false, lines)
    Dividers.render(buf)

    local ns = vim.api.nvim_create_namespace("nuntio_shared_headers")
    local marks = vim.api.nvim_buf_get_extmarks(buf, ns, 0, -1, { details = true })

    local function find_mark(row, hl_group, expected_text)
      for _, m in ipairs(marks) do
        if m[2] == row and m[4].hl_group == hl_group then
          local slice = lines[row + 1]:sub(m[3] + 1, m[4].end_col)
          if expected_text == nil or slice == expected_text then
            return m
          end
        end
      end
      return nil
    end

    -- Line 6 (row 5): GRPC {{grpc_host}}/nuntio.test.v1.EchoService/Echo
    local m_verb = find_mark(5, "NuntioMethodGrpc", "GRPC")
    assert_not_nil(m_verb, "GRPC verb highlighted with NuntioMethodGrpc")
    assert_eq(m_verb[3], 0)
    assert_eq(m_verb[4].end_col, 4)
    assert_eq(m_verb[4].priority, 135)

    local m_sep = find_mark(5, "NuntioSyntaxReset", " ")
    assert_not_nil(m_sep, "space after GRPC resets Tree-sitter URL underline")
    assert_eq(m_sep[3], 4)
    assert_eq(m_sep[4].end_col, 5)

    local m_target = find_mark(5, "NuntioUrl", "{{grpc_host}}/nuntio.test.v1.EchoService/Echo")
    assert_not_nil(m_target, "full gRPC target highlighted with NuntioUrl")
    assert_eq(m_target[4].priority, 130)

    local m_var = find_mark(5, "NuntioVariable", "{{grpc_host}}")
    assert_not_nil(m_var, "{{grpc_host}} highlighted with NuntioVariable above NuntioUrl")
    assert_eq(m_var[4].priority, 140)

    -- Line 7 (row 6): x-from-hello: {{hello.response.headers.x-shared-meta}}
    assert_not_nil(find_mark(6, "NuntioHeaderKey", "x-from-hello"))
    assert_not_nil(find_mark(6, "NuntioHeaderDelim", ":"))
    assert_not_nil(find_mark(6, "NuntioVariable", "{{hello.response.headers.x-shared-meta}}"))

    -- Line 8 (row 7): dotted gRPC metadata key
    assert_not_nil(find_mark(7, "NuntioHeaderKey", "custom.trace.id"))
    assert_not_nil(find_mark(7, "NuntioHeaderDelim", ":"))

    -- Line 9 (row 8): binary -bin metadata key
    assert_not_nil(find_mark(8, "NuntioHeaderKey", "x-payload-bin"))

    -- Line 16 (row 15): indented GRPC with IPv6 target
    assert_not_nil(find_mark(15, "NuntioSyntaxReset", "  "))
    assert_not_nil(find_mark(15, "NuntioMethodGrpc", "GRPC"))
    assert_not_nil(find_mark(15, "NuntioUrl", "[::1]:50051/helloworld.Greeter/SayHello"))

    -- Comments and body lines must NOT receive NuntioMethodGrpc
    assert_nil(find_mark(4, "NuntioMethodGrpc"), "comment line must not highlight GRPC")
    assert_nil(find_mark(11, "NuntioMethodGrpc"), "JSON body line must not highlight GRPC")
    assert_nil(find_mark(17, "NuntioMethodGrpc"), "gRPC body line must not highlight GRPC")
    assert_nil(find_mark(22, "NuntioMethodGrpc"), "HTTP body line must not highlight GRPC")

    vim.api.nvim_buf_delete(buf, { force = true })
  end)

  it("highlights GRPC method, full targets, variables, and dotted metadata in Vim regex syntax", function()
    vim.cmd("syntax on")
    local buf = vim.api.nvim_create_buf(true, false)
    vim.api.nvim_set_current_buf(buf)
    vim.bo[buf].filetype = "http"
    vim.api.nvim_buf_set_lines(buf, 0, -1, false, {
      "GRPC localhost:50051/helloworld.Greeter/SayHello",
      "GRPC [::1]:50051/helloworld.Greeter/SayHello",
      "GRPC {{grpc_host}}/nuntio.test.v1.EchoService/SayHello",
      "custom.trace.id: abc-123",
      "https://example.com/items",
    })
    vim.cmd("syntax sync fromstart")

    local function syn_at(lnum, col)
      return vim.fn.synIDattr(vim.fn.synID(lnum, col, 1), "name")
    end

    assert_eq(syn_at(1, 1), "httpMethodGrpc")
    assert_eq(syn_at(1, 6), "httpGrpcTarget")
    assert_eq(syn_at(1, 22), "httpGrpcTarget")

    assert_eq(syn_at(2, 1), "httpMethodGrpc")
    assert_eq(syn_at(2, 6), "httpGrpcTarget")

    assert_eq(syn_at(3, 1), "httpMethodGrpc")
    assert_eq(syn_at(3, 6), "httpVariable")
    assert_eq(syn_at(3, 20), "httpGrpcTarget")

    assert_eq(syn_at(4, 1), "httpHeaderName")
    assert_eq(syn_at(4, 8), "httpHeaderName")

    assert_eq(syn_at(5, 1), "httpUrl")

    vim.api.nvim_buf_delete(buf, { force = true })
  end)
end)

describe("gRPC Neovim native end-to-end integration", function()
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
    Config.setup({ transport = "native", native_path = native_bin, auto_run_dependencies = true })
    local orig_curl = Curl.execute
    local curl_calls = 0
    Curl.execute = function() curl_calls = curl_calls + 1; return 0 end
    local ok, err = pcall(fn, function() return curl_calls end)
    Curl.execute = orig_curl
    Config.setup({})
    if not ok then error(err, 0) end
  end

  it("executes unary gRPC, metadata/trailers, assertions, non-OK, chaining, streaming rejection, and cancellation live", function()
    with_live_native(function(get_curl_calls)
      Store.clear_history()
      local buf = new_http_buf({
        "@grpc_host = " .. grpc_host,
        "",
        "### 1. SayHello",
        "# @name hello",
        "# @assert status == OK",
        "# @assert status == 0",
        "# @assert header x-shared-meta == from-trailer",
        "# @assert header x-trace-bin == AQID",
        '# @assert body $.message == "Hello, Neovim!"',
        "GRPC {{grpc_host}}/nuntio.test.v1.EchoService/SayHello",
        "x-request-id: nvim-e2e-1",
        "",
        '{"name":"Neovim"}',
        "",
        "### 2. Chained Echo",
        "# @name chained_echo",
        "# @assert status == OK",
        '# @assert body $.text == "Hello, Neovim!"',
        "GRPC {{grpc_host}}/nuntio.test.v1.EchoService/Echo",
        "x-from-prev: {{hello.response.headers.x-shared-meta}}",
        "x-bin-bin: aGVsbG8=",
        "",
        '{"text":"{{hello.response.body.$.message}}","level":"ACTIVE"}',
        "",
        "### 3. Expected NOT_FOUND",
        "# @name not_found",
        "# @assert status == NOT_FOUND",
        "# @assert status == 5",
        "# @assert body $.message !exists",
        "GRPC {{grpc_host}}/nuntio.test.v1.EchoService/Fail",
        "",
        '{"code":5,"message":"record 99 missing"}',
        "",
        "### 4. Client-streaming rejected",
        "# @name stream_rpc",
        "GRPC {{grpc_host}}/nuntio.test.v1.EchoService/ClientStream",
        "",
        "{}",
        "",
        "### 5. Slow call for cancellation",
        "# @name slow_rpc",
        "GRPC {{grpc_host}}/nuntio.test.v1.EchoService/Slow",
        "",
        '{"delayMs":5000,"label":"cancel-me"}',
      })
      local blocks, doc_vars = Document.parse_document(vim.api.nvim_buf_get_lines(buf, 0, -1, false))

      -- Chained Echo automatically runs SayHello first
      local done1, ok1, resp1
      Runner.run_block(blocks[2], doc_vars, buf, vim.uv.cwd(), nil, function(ok, resp)
        done1, ok1, resp1 = true, ok, resp
      end, blocks)
      assert_true(vim.wait(5000, function() return done1 end, 20), "chained gRPC completed")
      assert_eq(ok1, true)
      assert_not_nil(resp1)
      assert_eq(resp1.protocol, "grpc")
      assert_eq(resp1.grpc_status, 0)
      assert_eq(resp1.grpc_status_name, "OK")
      assert_eq(resp1.json.text, "Hello, Neovim!")
      assert_eq(resp1.json.level, "ACTIVE")
      assert_eq(resp1.assertions.failed, 0)
      assert_eq(resp1.assertions.passed, 2)

      -- Completed non-OK NOT_FOUND response
      local done2, ok2, resp2
      Runner.run_block(blocks[3], doc_vars, buf, vim.uv.cwd(), nil, function(ok, resp)
        done2, ok2, resp2 = true, ok, resp
      end, blocks)
      assert_true(vim.wait(5000, function() return done2 end, 20), "non-OK gRPC completed")
      assert_eq(ok2, true)
      assert_not_nil(resp2)
      assert_eq(resp2.grpc_status, 5)
      assert_eq(resp2.grpc_status_name, "NOT_FOUND")
      assert_eq(resp2.body, "")
      assert_eq(resp2.assertions.failed, 0)
      assert_eq(resp2.assertions.passed, 3)

      -- Streaming method rejected cleanly
      local notifications = {}
      local orig_notify = vim.notify
      vim.notify = function(m) notifications[#notifications + 1] = tostring(m) end
      local done3, ok3, resp3
      Runner.run_block(blocks[4], doc_vars, buf, vim.uv.cwd(), nil, function(ok, resp)
        done3, ok3, resp3 = true, ok, resp
      end, blocks)
      assert_true(vim.wait(5000, function() return done3 end, 20), "streaming rejection completed")
      vim.notify = orig_notify
      assert_eq(ok3, false)
      assert_nil(resp3)
      local combined_notif = table.concat(notifications, "\n")
      assert_true(
        combined_notif:find("Client-streaming and bidirectional-streaming gRPC methods are not supported yet.", 1, true) ~= nil,
        combined_notif
      )

      -- Cancel an in-flight Slow gRPC call
      local done4, ok4, resp4
      Runner.run_block(blocks[5], doc_vars, buf, vim.uv.cwd(), nil, function(ok, resp)
        done4, ok4, resp4 = true, ok, resp
      end, blocks)
      assert_true(vim.wait(2000, function() return next(Native.active_jobs) ~= nil end, 10), "slow job started")
      Nuntio.cancel()
      assert_true(vim.wait(5000, function() return done4 end, 20), "slow job cancelled")
      assert_eq(ok4, false)
      assert_nil(resp4)

      -- Live capability discovery on the real native binary
      local caps = Native.probe_capabilities(native_bin)
      assert_true(caps.supported)
      assert_eq(caps.data.features.grpc.unary, true)
      assert_eq(caps.data.features.grpc.server_streaming, true)
      assert_eq(caps.data.features.grpc.reflection, true)
      assert_eq(caps.data.features.grpc.proto_files, true)
      assert_eq(caps.data.features.grpc.protoset, true)
      assert_eq(caps.data.features.grpc.streaming, false)

      -- Live local `# @proto` execution against a reflection-disabled server
      local norefl_port = nil
      local norefl_out = ""
      local norefl_job = vim.system({ grpc_server_bin, "--reflection", "none" }, {
        text = true,
        stdout = function(_, data)
          if data then
            norefl_out = norefl_out .. data
            local p = norefl_out:match("GRPC_TEST_SERVER_PORT=(%d+)")
            if p then norefl_port = tonumber(p) end
          end
        end,
      })
      assert_true(vim.wait(5000, function() return norefl_port ~= nil end, 20), "reflection-disabled server ready")

      local proto_buf = new_http_buf({
        "@grpc_host = 127.0.0.1:" .. tostring(norefl_port),
        "",
        "### Local proto SayHello (no server reflection)",
        "# @name local_hello",
        "# @proto ./cli/tests/fixtures/grpc/echo.proto",
        "# @proto-import ./cli/tests/fixtures/grpc",
        "# @assert status == OK",
        '# @assert body $.message == "Hello, LocalProto!"',
        "GRPC {{grpc_host}}/nuntio.test.v1.EchoService/SayHello",
        "",
        '{"name":"LocalProto"}',
      })
      local p_blocks, p_vars = Document.parse_document(vim.api.nvim_buf_get_lines(proto_buf, 0, -1, false))
      local done5, ok5, resp5
      Runner.run_block(p_blocks[1], p_vars, proto_buf, vim.uv.cwd(), nil, function(ok, resp)
        done5, ok5, resp5 = true, ok, resp
      end, p_blocks)
      assert_true(vim.wait(5000, function() return done5 end, 20), "local @proto gRPC completed")
      pcall(function() norefl_job:kill("sigterm") end)
      pcall(function() norefl_job:wait(2000) end)
      vim.api.nvim_buf_delete(proto_buf, { force = true })

      assert_eq(ok5, true)
      assert_not_nil(resp5)
      assert_eq(resp5.protocol, "grpc")
      assert_eq(resp5.grpc_status, 0)
      assert_eq(resp5.json.message, "Hello, LocalProto!")
      assert_eq(resp5.assertions.failed, 0)
      assert_eq(resp5.assertions.passed, 2)

      assert_eq(get_curl_calls(), 0, "curl must never run for gRPC")
      vim.api.nvim_buf_delete(buf, { force = true })
    end)
  end)

  pcall(function() srv_job:kill("sigterm") end)
  pcall(function() srv_job:wait(2000) end)
end)
