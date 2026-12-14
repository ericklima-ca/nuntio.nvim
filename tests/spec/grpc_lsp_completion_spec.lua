local Completion = require("nuntio.lsp.completion")
local Config = require("nuntio.config")
local GrpcCompletion = require("nuntio.lsp.grpc_completion")
local Hover = require("nuntio.lsp.hover")

local function new_http_buf(lines, name)
  local buf = vim.api.nvim_create_buf(true, false)
  if name then
    vim.api.nvim_buf_set_name(buf, name)
  end
  vim.bo[buf].filetype = "http"
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, lines)
  return buf
end

local function make_sample_schema(source)
  return {
    version = 1,
    source = source or "reflection",
    services = {
      {
        full_name = "nuntio.test.admin.AdminService",
        methods = {
          {
            name = "GetInfo",
            full_name = "nuntio.test.admin.AdminService/GetInfo",
            client_streaming = false,
            server_streaming = false,
            input_type = "nuntio.test.admin.InfoRequest",
            output_type = "nuntio.test.admin.InfoReply",
          },
        },
      },
      {
        full_name = "nuntio.test.v1.EchoService",
        methods = {
          {
            name = "Echo",
            full_name = "nuntio.test.v1.EchoService/Echo",
            client_streaming = false,
            server_streaming = false,
            input_type = "nuntio.test.v1.EchoRequest",
            output_type = "nuntio.test.v1.EchoReply",
          },
          {
            name = "SayHello",
            full_name = "nuntio.test.v1.EchoService/SayHello",
            client_streaming = false,
            server_streaming = false,
            input_type = "nuntio.test.v1.HelloRequest",
            output_type = "nuntio.test.v1.HelloReply",
          },
          {
            name = "ServerStream",
            full_name = "nuntio.test.v1.EchoService/ServerStream",
            client_streaming = false,
            server_streaming = true,
            input_type = "nuntio.test.v1.StreamRequest",
            output_type = "nuntio.test.v1.StreamReply",
          },
        },
      },
    },
    messages = {
      ["nuntio.test.v1.HelloRequest"] = {
        full_name = "nuntio.test.v1.HelloRequest",
        fields = {
          { name = "name", json_name = "name", number = 1, kind = "string", repeated = false, is_map = false },
        },
      },
      ["nuntio.test.v1.HelloReply"] = {
        full_name = "nuntio.test.v1.HelloReply",
        fields = {
          { name = "message", json_name = "message", number = 1, kind = "string", repeated = false, is_map = false },
        },
      },
      ["nuntio.test.v1.EchoRequest"] = {
        full_name = "nuntio.test.v1.EchoRequest",
        fields = {
          { name = "text", json_name = "text", number = 1, kind = "string", repeated = false, is_map = false },
          { name = "big_signed", json_name = "bigSigned", number = 2, kind = "int64", repeated = false, is_map = false },
          { name = "level", json_name = "level", number = 3, kind = "enum", repeated = false, is_map = false, type_name = "nuntio.test.v1.Level" },
          { name = "detail", json_name = "detail", number = 4, kind = "message", repeated = false, is_map = false, type_name = "nuntio.test.common.Detail" },
          { name = "tags", json_name = "tags", number = 5, kind = "string", repeated = true, is_map = false },
          { name = "scores", json_name = "scores", number = 6, kind = "map", repeated = false, is_map = true, map_key_kind = "string", map_value_kind = "int32" },
          { name = "created_at", json_name = "createdAt", number = 7, kind = "message", repeated = false, is_map = false, type_name = "google.protobuf.Timestamp", wkt = "timestamp" },
        },
      },
      ["nuntio.test.common.Detail"] = {
        full_name = "nuntio.test.common.Detail",
        fields = {
          { name = "label", json_name = "label", number = 1, kind = "string", repeated = false, is_map = false },
          { name = "counter", json_name = "counter", number = 2, kind = "int64", repeated = false, is_map = false },
        },
      },
    },
    enums = {
      ["nuntio.test.v1.Level"] = {
        full_name = "nuntio.test.v1.Level",
        values = { "LEVEL_UNSPECIFIED", "ACTIVE", "ARCHIVED" },
      },
    },
  }
end

local function labels_of(res)
  local map = {}
  local list = {}
  for _, item in ipairs((res and res.items) or {}) do
    map[item.label] = item
    list[#list + 1] = item.label
  end
  return map, list
end

describe("gRPC reflection and local-schema LSP completion", function()
  it("completes services and methods on GRPC target lines with exact textEdit ranges and unary-first sorting", function()
    GrpcCompletion.clear()
    local lines = {
      "@grpc_host = localhost:50051",
      "",
      "### Service target",
      "GRPC {{grpc_host}}/nuntio.",
      "",
      "### Method target",
      "GRPC {{grpc_host}}/nuntio.test.v1.EchoService/",
    }
    local buf = new_http_buf(lines)
    local ctx = GrpcCompletion.resolve_block_context(buf, lines, 3)
    assert_not_nil(ctx)
    assert_not_nil(ctx.cache_key)
    GrpcCompletion.set_cached_schema(ctx.cache_key, make_sample_schema("reflection"), "reflection")

    -- 1. Service completion on line 4 (`GRPC {{grpc_host}}/nuntio.`)
    local svc_res = Completion.get_completions(buf, 3, #lines[4])
    assert_not_nil(svc_res)
    local svc_map = labels_of(svc_res)
    assert_not_nil(svc_map["nuntio.test.v1.EchoService"])
    assert_not_nil(svc_map["nuntio.test.admin.AdminService"])
    assert_eq(svc_map["nuntio.test.v1.EchoService"].textEdit.newText, "nuntio.test.v1.EchoService/")
    assert_eq(svc_map["nuntio.test.v1.EchoService"].textEdit.range.start.character, #"GRPC {{grpc_host}}/")
    assert_eq(svc_map["nuntio.test.v1.EchoService"].textEdit.range["end"].character, #lines[4])

    -- 2. Method completion on line 7 (`GRPC {{grpc_host}}/nuntio.test.v1.EchoService/`)
    local meth_res = Completion.get_completions(buf, 6, #lines[7])
    assert_not_nil(meth_res)
    local meth_map = labels_of(meth_res)
    assert_not_nil(meth_map["SayHello"])
    assert_not_nil(meth_map["Echo"])
    assert_not_nil(meth_map["ServerStream"])
    assert_true(meth_map["SayHello"].sortText < meth_map["ServerStream"].sortText, "unary methods must sort before streaming")
    assert_eq(meth_map["SayHello"].textEdit.newText, "SayHello")
    assert_eq(meth_map["SayHello"].textEdit.range.start.character, #"GRPC {{grpc_host}}/nuntio.test.v1.EchoService/")

    vim.api.nvim_buf_delete(buf, { force = true })
    GrpcCompletion.clear()
  end)

  it("completes top-level, nested message, and enum fields inside GRPC JSON request bodies", function()
    GrpcCompletion.clear()
    local lines = {
      "### Echo request",
      "GRPC localhost:50051/nuntio.test.v1.EchoService/Echo",
      "",
      "{",
      '  "text": "hello",',
      "  ",
      '  "level": "',
      '  "detail": {',
      "    ",
      "  }",
      "}",
    }
    local buf = new_http_buf(lines)
    local ctx = GrpcCompletion.resolve_block_context(buf, lines, 1)
    GrpcCompletion.set_cached_schema(ctx.cache_key, make_sample_schema("local"), "local schema")

    -- 1. Top-level fields on line 6 (`  `): omits already-present `text`, includes canonical json_names + placeholders
    local top_res = Completion.get_completions(buf, 5, 2)
    local top_map = labels_of(top_res)
    assert_nil(top_map["text"], "already-present field must not be re-suggested")
    assert_not_nil(top_map["bigSigned"])
    assert_eq(top_map["bigSigned"].textEdit.newText, '"bigSigned": "0"')
    assert_not_nil(top_map["tags"])
    assert_eq(top_map["tags"].textEdit.newText, '"tags": []')
    assert_not_nil(top_map["scores"])
    assert_eq(top_map["scores"].textEdit.newText, '"scores": {}')
    assert_not_nil(top_map["createdAt"])
    assert_eq(top_map["createdAt"].textEdit.newText, '"createdAt": "2026-01-01T00:00:00Z"')

    -- 2. Enum value completion on line 7 (`  "level": "`)
    local enum_res = Completion.get_completions(buf, 6, #lines[7])
    local enum_map = labels_of(enum_res)
    assert_not_nil(enum_map["ACTIVE"])
    assert_not_nil(enum_map["ARCHIVED"])
    assert_not_nil(enum_map["LEVEL_UNSPECIFIED"])
    assert_eq(enum_map["ACTIVE"].textEdit.newText, 'ACTIVE"')

    -- 3. Nested message completion on line 9 inside `"detail": {`
    local nested_lines = {
      "### Echo nested",
      "GRPC localhost:50051/nuntio.test.v1.EchoService/Echo",
      "",
      "{",
      '  "detail": {',
      "    ",
      "  }",
      "}",
    }
    local nbuf = new_http_buf(nested_lines)
    local nctx = GrpcCompletion.resolve_block_context(nbuf, nested_lines, 1)
    GrpcCompletion.set_cached_schema(nctx.cache_key, make_sample_schema("local"), "local schema")
    local nested_res = Completion.get_completions(nbuf, 5, 4)
    local nested_map = labels_of(nested_res)
    assert_not_nil(nested_map["label"], "nested Detail.label must complete")
    assert_not_nil(nested_map["counter"], "nested Detail.counter must complete")
    assert_eq(nested_map["counter"].textEdit.newText, '"counter": "0"')
    assert_nil(nested_map["text"], "parent EchoRequest fields must not bleed into Detail")

    -- 4. Hover on cached gRPC method target shows input/output fields
    local hov = Hover.get_hover(nbuf, 1, #"GRPC localhost:50051/nuntio.test.v1.EchoService/Ec")
    assert_not_nil(hov)
    assert_true(hov.contents.value:find("EchoService/Echo", 1, true) ~= nil, hov.contents.value)
    assert_true(hov.contents.value:find("bigSigned", 1, true) ~= nil, hov.contents.value)

    vim.api.nvim_buf_delete(buf, { force = true })
    vim.api.nvim_buf_delete(nbuf, { force = true })
    GrpcCompletion.clear()
  end)

  it("enforces remote trust boundary and keeps auth secrets opaque in cache keys", function()
    GrpcCompletion.clear()
    Config.setup({})

    -- Loopback authorities trusted by default; remote authorities blocked until explicitly trusted
    assert_true(GrpcCompletion.is_trusted_endpoint("localhost:50051", "plaintext"))
    assert_true(GrpcCompletion.is_trusted_endpoint("127.0.0.1:50051", "plaintext"))
    assert_true(GrpcCompletion.is_trusted_endpoint("[::1]:50051", "plaintext"))
    assert_eq(GrpcCompletion.is_trusted_endpoint("api.example.com:443", "tls"), false)

    local sentinel = "super-secret-reflection-token-4242"
    local remote_lines = {
      "GRPC grpcs://api.example.com/pkg.Svc/",
      "authorization: Bearer " .. sentinel,
    }
    local buf = new_http_buf(remote_lines)
    local ctx = GrpcCompletion.resolve_block_context(buf, remote_lines, 0)
    assert_not_nil(ctx)
    assert_nil(ctx.cache_key:find(sentinel, 1, true), "secret token must NEVER appear in cache key")

    local schema, status = GrpcCompletion.get_or_fetch(ctx)
    assert_nil(schema)
    assert_eq(status, "untrusted", "untrusted remote endpoint must not trigger background reflection")

    -- Explicit session trust unlocks remote endpoint
    GrpcCompletion.trust_endpoint("api.example.com:443", "tls")
    assert_true(GrpcCompletion.is_trusted_endpoint("api.example.com:443", "tls"))

    -- Different auth contexts produce distinct cache keys
    local lines_b = {
      "GRPC grpcs://api.example.com/pkg.Svc/",
      "authorization: Bearer different-token-9999",
    }
    local buf_b = new_http_buf(lines_b)
    local ctx_b = GrpcCompletion.resolve_block_context(buf_b, lines_b, 0)
    assert_true(ctx.cache_key ~= ctx_b.cache_key, "distinct auth tokens must isolate cache keys")

    vim.api.nvim_buf_delete(buf, { force = true })
    vim.api.nvim_buf_delete(buf_b, { force = true })
    GrpcCompletion.clear()
  end)
end)

-- Live integration tests (executed in CI native job when binaries are exported)
local native_bin = vim.env.NUNTIO_NATIVE_BIN
local grpc_server_bin = vim.env.NUNTIO_GRPC_TEST_SERVER
if native_bin and native_bin ~= "" and vim.fn.executable(native_bin) == 1 then
  describe("gRPC LSP completion live integration", function()
    it("introspects local # @proto offline without a running server and completes services, methods, and body fields", function()
      GrpcCompletion.clear()
      Config.setup({ transport = "native", native_path = native_bin })

      local lines = {
        "### Local proto completion",
        "# @proto ./cli/tests/fixtures/grpc/echo.proto",
        "# @proto-import ./cli/tests/fixtures/grpc",
        "GRPC localhost:59999/nuntio.test.v1.EchoService/Echo",
        "",
        "{",
        "  ",
        "}",
      }
      local buf = new_http_buf(lines)
      local ctx = GrpcCompletion.resolve_block_context(buf, lines, 3)
      assert_not_nil(ctx)
      assert_not_nil(ctx.local_schema)

      local done, schema, err
      GrpcCompletion.get_or_fetch(ctx, {
        on_done = function(s, e)
          done, schema, err = true, s, e
        end,
      })
      assert_true(vim.wait(5000, function() return done end, 20), "offline local .proto introspect timed out")
      assert_nil(err, tostring(err))
      assert_not_nil(schema)
      assert_eq(schema.source, "local")

      -- Body completion now resolves directly from the cached local schema
      local res = Completion.get_completions(buf, 6, 2)
      local map = labels_of(res)
      assert_not_nil(map["text"])
      assert_not_nil(map["bigSigned"])
      assert_not_nil(map["detail"])

      vim.api.nvim_buf_delete(buf, { force = true })
      Config.setup({})
      GrpcCompletion.clear()
    end)

    if grpc_server_bin and grpc_server_bin ~= "" and vim.fn.executable(grpc_server_bin) == 1 then
      it("introspects live gRPC server reflection asynchronously and completes services, methods, and enums", function()
        GrpcCompletion.clear()
        Config.setup({ transport = "native", native_path = native_bin })

        local port = nil
        local out = ""
        local job = vim.system({ grpc_server_bin, "--port", "0" }, {
          text = true,
          stdout = function(_, d)
            if d then
              out = out .. d
              local p = out:match("GRPC_TEST_SERVER_PORT=(%d+)")
              if p then port = tonumber(p) end
            end
          end,
        })
        assert_true(vim.wait(5000, function() return port ~= nil end, 20), "grpc_test_server ready")

        local lines = {
          "@grpc_host = 127.0.0.1:" .. tostring(port),
          "",
          "### Live reflected completion",
          "GRPC {{grpc_host}}/nuntio.test.v1.EchoService/Echo",
          "",
          "{",
          '  "level": "',
          "}",
        }
        local buf = new_http_buf(lines)
        local ctx = GrpcCompletion.resolve_block_context(buf, lines, 3)
        assert_not_nil(ctx)

        -- First completion call triggers async reflection non-blockingly (`isIncomplete = true`)
        local first = Completion.get_completions(buf, 6, #lines[7])
        assert_not_nil(first)
        assert_eq(first.isIncomplete, true)

        -- Wait for async reflection to finish populating cache
        local ready = vim.wait(5000, function()
          local r = Completion.get_completions(buf, 6, #lines[7])
          return r and not r.isIncomplete and #(r.items or {}) > 0
        end, 25)
        pcall(function() job:kill("sigterm") end)
        pcall(function() job:wait(2000) end)

        assert_true(ready, "live reflection completion did not populate cache in time")
        local second = Completion.get_completions(buf, 6, #lines[7])
        local enum_map = labels_of(second)
        assert_not_nil(enum_map["ACTIVE"])
        assert_not_nil(enum_map["ARCHIVED"])

        vim.api.nvim_buf_delete(buf, { force = true })
        Config.setup({})
        GrpcCompletion.clear()
      end)
    end
  end)
end
