local Document = require("nuntio.parser.document")
local Grpc = require("nuntio.grpc")
local Request = require("nuntio.request")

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
