local Document = require("nuntio.parser.document")
local RequestIndex = require("nuntio.parser.request_index")
local RequestVars = require("nuntio.parser.request_vars")
local RequestId = require("nuntio.request_id")
local Store = require("nuntio.store")
local Request = require("nuntio.request")
local Runner = require("nuntio.runner")
local Curl = require("nuntio.transport.curl")
local Utils = require("nuntio.utils")

local function parse(text)
  return Document.parse_document(Utils.split_lines(text))
end

describe("Semantic request index", function()
  it("reports all duplicate explicit declarations without treating duplicate headings as errors", function()
    local blocks = parse([[
### Shared heading
# @name same
GET /one

### Shared heading
# @name same
GET /two

### Shared heading
# @name same
GET /three
]])
    local index = RequestIndex.build(blocks, "file:/one.http")
    local duplicates = RequestIndex.get_duplicates(index)
    assert_eq(#duplicates, 1)
    assert_eq(duplicates[1].name, "same")
    assert_eq(#duplicates[1].declarations, 3)
    assert_eq(RequestIndex.resolve(index, "Shared heading").status, "ambiguous")
    assert_eq(RequestIndex.resolve(index, "same").status, "ambiguous")
  end)

  it("isolates identical names in separate document indexes", function()
    local first = parse("# @name shared\nGET /first")
    local second = parse("# @name shared\nGET /second")
    assert_eq(RequestIndex.resolve(RequestIndex.build(first, "file:/first.http"), "shared").status, "resolved")
    assert_eq(RequestIndex.resolve(RequestIndex.build(second, "file:/second.http"), "shared").status, "resolved")
  end)

  it("treats a heading alias colliding with an explicit name as ambiguous", function()
    local blocks = parse([[
### lookup
GET /first

### Other
# @name lookup
GET /second
]])
    local result = RequestIndex.resolve(RequestIndex.build(blocks), "lookup")
    assert_eq(result.status, "ambiguous")
    assert_eq(#result.candidates, 2)
  end)

  it("rejects undefined and ambiguous dependencies before selecting a block", function()
    local ambiguous = parse([[
### First
# @name duplicate
GET /one

### Second
# @name duplicate
GET /two

### target
GET /{{duplicate.response.body.id}}
]])
    local index = RequestIndex.build(ambiguous, "file:/api.http")
    local ctx = { index = index, all_blocks = ambiguous }
    local order, err = RequestVars.resolve_dependency_order(ambiguous[3], ambiguous, nil, ctx)
    assert_nil(order)
    assert_true(err:find("Ambiguous reference 'duplicate'", 1, true) ~= nil)

    local undefined = parse("GET /{{missing.request.url}}")
    local order2, err2 = RequestVars.resolve_dependency_order(undefined[1], undefined, nil, {
      index = RequestIndex.build(undefined),
      all_blocks = undefined,
    })
    assert_nil(order2)
    assert_true(err2:find("Undefined request reference 'missing'", 1, true) ~= nil)
  end)

  it("detects cycles by block identity and permits independent same-heading requests", function()
    local cycle = parse([[
### First
# @name first
GET /{{second.response.body.id}}

### Second
# @name second
GET /{{first.response.body.id}}
]])
    local order, err = RequestVars.resolve_dependency_order(cycle[1], cycle, nil, {
      index = RequestIndex.build(cycle),
      all_blocks = cycle,
    })
    assert_nil(order)
    assert_true(err:find("circular dependency", 1, true) ~= nil)

    local independent = parse([[
### repeated
GET /one

### repeated
GET /two
]])
    local independent_order, independent_err = RequestVars.resolve_dependency_order(independent[1], independent, nil, {
      index = RequestIndex.build(independent),
      all_blocks = independent,
    })
    assert_eq(independent_err, nil)
    assert_eq(#independent_order, 0)
  end)

  it("blocks transport before sending any request for an ambiguous dependency", function()
    local text = [[
### First
# @name collision
GET /one

### Second
# @name collision
GET /two

### Target
GET /{{collision.response.body.id}}
]]
    local bufnr = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_buf_set_lines(bufnr, 0, -1, false, Utils.split_lines(text))
    local blocks = parse(text)
    local old_execute = Curl.execute
    local transport_calls, completed = 0, nil
    Curl.execute = function() transport_calls = transport_calls + 1 end
    Runner.run_block(blocks[3], {}, bufnr, vim.uv.cwd(), nil, function(success)
      completed = success
    end, blocks)
    Curl.execute = old_execute
    assert_eq(transport_calls, 0)
    assert_eq(completed, false)
    vim.api.nvim_buf_delete(bufnr, { force = true })
  end)

  it("uses the whole document for semantic validation during visual execution", function()
    Store.clear_history()
    local old_buf = vim.api.nvim_get_current_buf()
    local bufnr = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_set_current_buf(bufnr)
    vim.api.nvim_buf_set_lines(bufnr, 0, -1, false, {
      "### Hidden", "# @name collision", "GET /hidden", "",
      "### Selected", "# @name collision", "GET /selected", "",
      "### Target", "GET /target/{{collision.response.body.id}}",
    })
    vim.api.nvim_buf_set_mark(bufnr, "<", 5, 0, {})
    vim.api.nvim_buf_set_mark(bufnr, ">", 10, 0, {})
    vim.api.nvim_win_set_cursor(0, { 5, 0 })
    local calls = {}
    local old_execute = Curl.execute
    Curl.execute = function(request, callback)
      calls[#calls + 1] = request.url
      callback({ status = 200, status_text = "OK", headers = {}, raw_headers = "",
        cookies = {}, body = '{"id":"old"}', duration_ms = 1, stats = {} })
    end
    vim.keymap.set("x", "Z", function() require("nuntio").run() end, { buffer = bufnr })
    local keys = vim.api.nvim_replace_termcodes("V5jZ", true, false, true)
    vim.api.nvim_feedkeys(keys, "xt", false)
    vim.wait(200, function() return #calls > 1 end, 10)
    Curl.execute = old_execute
    vim.api.nvim_set_current_buf(old_buf)
    vim.api.nvim_buf_delete(bufnr, { force = true })
    Store.clear_history()
    assert_eq(#calls, 1, vim.inspect(calls))
    assert_eq(calls[1], "/selected")
  end)

  it("runs a valid visual command range with full-document variables and identity", function()
    Store.clear_history()
    local old_buf = vim.api.nvim_get_current_buf()
    local bufnr = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_set_current_buf(bufnr)
    vim.api.nvim_buf_set_lines(bufnr, 0, -1, false, {
      "@base = api", "### First", "# @name first", "GET /{{base}}/one", "",
      "### Target", "GET /target/{{first.response.body.id}}", "",
      "### Outside", "GET /never",
    })
    if vim.fn.exists(":Nuntio") == 0 then vim.cmd("runtime plugin/nuntio.lua") end
    local calls = {}
    local old_execute = Curl.execute
    Curl.execute = function(request, callback)
      calls[#calls + 1] = request.url
      callback({ status = 200, status_text = "OK", headers = {}, raw_headers = "",
        cookies = {}, body = '{"id":"old"}', duration_ms = 1, stats = {} })
    end
    vim.cmd("2,7Nuntio run")
    vim.wait(1000, function() return #calls >= 2 end, 10)
    Curl.execute = old_execute
    vim.api.nvim_set_current_buf(old_buf)
    vim.api.nvim_buf_delete(bufnr, { force = true })
    Store.clear_history()
    assert_eq(vim.inspect(calls), vim.inspect({ "/api/one", "/target/old" }))
  end)

  it("does not use a historical name alias for a changed logical declaration", function()
    Store.clear_history()
    local bufnr = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_buf_set_lines(bufnr, 0, -1, false, {
      "# @name stable",
      "GET /original",
    })
    local original_blocks = parse("# @name stable\nGET /original")
    local old_ref = RequestId.from_block(original_blocks[1], bufnr, original_blocks)
    Store.add_response({
      id = "old-stable-response",
      name = "stable",
      method = "GET",
      url = "/original",
      status = 200,
      body = '{"id":"old"}',
      headers = {},
      request_ref = old_ref,
      request_snapshot = { method = "GET", url = "/original", headers = {}, body = "" },
    })
    local former_peer = parse([[
### Former peer
# @name stable
GET /former-peer
]])
    Store.add_response({
      id = "old-peer-response",
      name = "stable",
      method = "GET",
      url = "/former-peer",
      status = 200,
      body = '{"id":"peer"}',
      headers = {},
      request_ref = RequestId.from_block(former_peer[1], bufnr, former_peer),
      request_snapshot = { method = "GET", url = "/former-peer", headers = {}, body = "" },
    })

    local current_blocks = parse("# @name stable\nGET /replacement")
    vim.api.nvim_buf_set_lines(bufnr, 0, -1, false, {
      "# @name stable",
      "GET /replacement",
    })
    local source_key, filepath, rel_path = RequestId.source_for_buffer(bufnr)
    local request_ctx = {
      index = RequestIndex.build(current_blocks, source_key),
      all_blocks = current_blocks,
      bufnr = bufnr,
      source = { source_key = source_key, filepath = filepath, rel_path = rel_path },
    }

    local heuristic = Store.find_response_for_request(
      RequestId.from_block(current_blocks[1], bufnr, current_blocks),
      current_blocks
    )
    assert_eq(heuristic, Store.history[2], "legacy history navigation remains heuristic")
    assert_nil(Store.get_by_name("stable", request_ctx), "semantic resolution rejects stale history")
    assert_nil(RequestVars.resolve("stable.response.body.$.id", nil, request_ctx))

    Store.add_response({
      id = "stable-latest-response",
      name = "stable",
      method = "GET",
      url = "/replacement",
      status = 200,
      body = '{"id":"latest"}',
      headers = {},
      request_ref = RequestId.from_block(current_blocks[1], bufnr, current_blocks),
      request_snapshot = { method = "GET", url = "/replacement", headers = {}, body = "" },
    })
    assert_eq(RequestVars.resolve("stable.response.body.$.id", nil, request_ctx), "latest")
    vim.api.nvim_buf_delete(bufnr, { force = true })
    Store.clear_history()
  end)

  it("does not reuse a removed duplicate's response for local variables or identical declarations", function()
    Store.clear_history()
    local bufnr = vim.api.nvim_create_buf(false, true)
    local text = "### First\n# @name same\n@host = first\nGET /{{host}}\n\n"
      .. "### Second\n# @name same\n@host = second\nGET /{{host}}"
    vim.api.nvim_buf_set_lines(bufnr, 0, -1, false, Utils.split_lines(text))
    local blocks, doc_vars = parse(text)
    local first_alone = parse("### First\n# @name same\n@host = first\nGET /{{host}}")
    local prior_unique = RequestId.from_block(first_alone[1], bufnr, first_alone)
    local old_execute, calls, completed = Curl.execute, 0, false
    Curl.execute = function(request, callback)
      calls = calls + 1
      callback({ status = 200, status_text = "OK", headers = {}, raw_headers = "",
        cookies = {}, body = '{"id":"old"}', duration_ms = 1, stats = {} })
    end
    Runner.run_block(blocks[1], doc_vars, bufnr, vim.uv.cwd(), nil, function(success) completed = success end, blocks)
    Curl.execute = old_execute
    assert_eq(calls, 1)
    assert_true(completed)
    local remaining = parse("### Second\n# @name same\n@host = second\nGET /{{host}}")
    local source_key, filepath, rel_path = RequestId.source_for_buffer(bufnr)
    local ctx = { index = RequestIndex.build(remaining, source_key), all_blocks = remaining, bufnr = bufnr,
      source = { source_key = source_key, filepath = filepath, rel_path = rel_path } }
    assert_nil(RequestVars.resolve("same.response.body.$.id", nil, ctx))
    local remaining_ref = RequestId.from_block(remaining[1], bufnr, remaining)
    assert_eq(prior_unique.fingerprint, remaining_ref.fingerprint, "historical navigation keeps its fingerprint")
    assert_true(not RequestId.same_semantic_identity(prior_unique, remaining_ref), "local variables change semantic identity")

    local same_content = parse("### Second\n# @name same\n@host = first\nGET /{{host}}")
    ctx.index, ctx.all_blocks = RequestIndex.build(same_content, source_key), same_content
    assert_nil(RequestVars.resolve("same.response.body.$.id", nil, ctx),
      "a response created while declarations conflicted must not be reused")
    Store.add_response({ id = "fresh", name = "same", status = 200, body = '{"id":"fresh"}',
      headers = {}, request_ref = RequestId.from_block(same_content[1], bufnr, same_content) })
    assert_eq(RequestVars.resolve("same.response.body.$.id", nil, ctx), "fresh")
    local headings = parse("### Shared label\n# @name one\nGET /one\n\n### Shared label\n# @name two\nGET /two")
    local heading_ref = RequestId.from_block(headings[1], bufnr, headings)
    assert_true(RequestId.same_semantic_identity(heading_ref, heading_ref), "duplicate headings do not invalidate unique explicit names")
    Store.clear_history()
    vim.api.nvim_buf_delete(bufnr, { force = true })
  end)

  it("discovers indirect document-variable references and blocks invalid transport", function()
    local text = [[
@nested = {{collision.response.body.id}}

### First
# @name collision
GET /one

### Second
# @name collision
GET /two

### Target
GET /{{nested}}
]]
    local bufnr = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_buf_set_lines(bufnr, 0, -1, false, Utils.split_lines(text))
    local blocks, doc_vars = parse(text)
    local old_execute = Curl.execute
    local transport_calls, completed = 0, nil
    Curl.execute = function() transport_calls = transport_calls + 1 end
    Runner.run_block(blocks[3], doc_vars, bufnr, vim.uv.cwd(), nil, function(success)
      completed = success
    end, blocks)
    Curl.execute = old_execute
    assert_eq(transport_calls, 0)
    assert_eq(completed, false)
    vim.api.nvim_buf_delete(bufnr, { force = true })
  end)

  it("blocks undefined references introduced by interpolated file bodies", function()
    local directory = vim.fn.tempname()
    vim.fn.mkdir(directory, "p")
    local file = vim.fs.joinpath(directory, "payload.json")
    Utils.write_file(file, '{"id":"{{missing.response.body.id}}"}')
    local text = "POST /target\nContent-Type: application/json\n\n< " .. file
    local bufnr = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_buf_set_lines(bufnr, 0, -1, false, Utils.split_lines(text))
    local blocks, doc_vars = parse(text)
    local old_execute = Curl.execute
    local transport_calls, completed = 0, nil
    Curl.execute = function() transport_calls = transport_calls + 1 end
    Runner.run_block(blocks[1], doc_vars, bufnr, directory, nil, function(success)
      completed = success
    end, blocks)
    Curl.execute = old_execute
    assert_eq(transport_calls, 0)
    assert_eq(completed, false)
    vim.api.nvim_buf_delete(bufnr, { force = true })
    vim.fn.delete(directory, "rf")
  end)

  it("discovers references nested in environment variables", function()
    local directory = vim.fn.tempname()
    vim.fn.mkdir(directory, "p")
    Utils.write_file(vim.fs.joinpath(directory, ".env"), "NESTED={{missing.response.body.id}}\n")
    local text = "GET /{{NESTED}}"
    local bufnr = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_buf_set_lines(bufnr, 0, -1, false, Utils.split_lines(text))
    local blocks, doc_vars = parse(text)
    local old_execute = Curl.execute
    local transport_calls, completed = 0, nil
    Curl.execute = function() transport_calls = transport_calls + 1 end
    Runner.run_block(blocks[1], doc_vars, bufnr, directory, nil, function(success)
      completed = success
    end, blocks)
    Curl.execute = old_execute
    assert_eq(transport_calls, 0)
    assert_eq(completed, false)
    vim.api.nvim_buf_delete(bufnr, { force = true })
    vim.fn.delete(directory, "rf")
  end)

  it("keeps the final resolved-request guard active when graph preflight is bypassed", function()
    local text = "@nested = {{missing.response.body.id}}\nGET /{{nested}}"
    local bufnr = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_buf_set_lines(bufnr, 0, -1, false, Utils.split_lines(text))
    local blocks, doc_vars = parse(text)
    local old_execute = Curl.execute
    local transport_calls, completed = 0, nil
    Curl.execute = function() transport_calls = transport_calls + 1 end
    Runner.run_block(blocks[1], doc_vars, bufnr, vim.uv.cwd(), nil, function(success)
      completed = success
    end, blocks, { skip_dependency_validation = true })
    Curl.execute = old_execute
    assert_eq(transport_calls, 0)
    assert_eq(completed, false)
    vim.api.nvim_buf_delete(bufnr, { force = true })
  end)

  it("does not reject ordinary unresolved template placeholders", function()
    local block = parse("GET /{{ordinary_template}}")[1]
    local resolved = Request.resolve(block, {}, vim.uv.cwd(), nil, nil, {
      env = { vars = {}, default_headers = {} },
    })
    local valid, errors = Request.validate_resolved(resolved)
    assert_true(valid, vim.inspect(errors))
    assert_eq(resolved.url, "/{{ordinary_template}}")
  end)

  it("preserves intentionally raw file placeholders at the final validation boundary", function()
    local directory = vim.fn.tempname()
    vim.fn.mkdir(directory, "p")
    local file = vim.fs.joinpath(directory, "raw.txt")
    Utils.write_file(file, "{{missing.response.body.id}}")
    local blocks = parse("POST /target\n\n<@ " .. file)
    assert_true(blocks[1].body_file:sub(1, 1) == "@")
    local resolved = Request.resolve(blocks[1], {}, directory, nil, nil, { env = { vars = {}, default_headers = {} } })
    local valid, errors = Request.validate_resolved(resolved)
    assert_true(valid, vim.inspect(errors))
    assert_eq(resolved.body, "{{missing.response.body.id}}")
    vim.fn.delete(directory, "rf")
  end)

  it("reports all duplicate names and reference diagnostics, then clears them after edits", function()
    local Diagnostics = require("nuntio.lsp.diagnostics")
    local text = [[
### One
# @name repeated
GET /one

### Two
# @name repeated
GET /two

### Target
X-Request: {{repeated.request.url}}
GET /target/{{missing.response.body.id}}
]]
    local bufnr = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_buf_set_lines(bufnr, 0, -1, false, Utils.split_lines(text))
    Diagnostics.check(bufnr)
    local diagnostics = vim.diagnostic.get(bufnr)
    local duplicate_count, ambiguous_count, undefined_count = 0, 0, 0
    for _, diagnostic in ipairs(diagnostics) do
      if diagnostic.message:find("Duplicate request name", 1, true) then
        duplicate_count = duplicate_count + 1
        assert_eq(diagnostic.severity, vim.diagnostic.severity.ERROR)
        assert_true(diagnostic.end_col > diagnostic.col)
      elseif diagnostic.message:find("Ambiguous request reference", 1, true) then
        ambiguous_count = ambiguous_count + 1
      elseif diagnostic.message:find("Undefined request reference", 1, true) then
        undefined_count = undefined_count + 1
      end
    end
    assert_eq(duplicate_count, 2)
    assert_eq(ambiguous_count, 1)
    assert_eq(undefined_count, 1)

    local CodeActions = require("nuntio.lsp.code_actions")
    local declaration_actions = CodeActions.get_code_actions(bufnr, 5)
    local has_rename = false
    for _, action in ipairs(declaration_actions) do
      if action.title:find("Rename duplicate", 1, true) then has_rename = action.edit ~= nil end
    end
    assert_true(has_rename)

    local reference_line = vim.api.nvim_buf_get_lines(bufnr, 9, 10, false)[1]
    local reference_col = reference_line:find("repeated", 1, true)
    local definitions = CodeActions.get_definitions(bufnr, 9, reference_col + 2)
    assert_eq(#definitions, 2)

    vim.api.nvim_buf_set_lines(bufnr, 5, 6, false, { "# @name renamed" })
    vim.api.nvim_buf_set_lines(bufnr, 9, 10, false, { "X-Request: {{renamed.request.url}}" })
    vim.api.nvim_buf_set_lines(bufnr, 10, 11, false, { "GET /target/{{renamed.response.body.id}}" })
    Diagnostics.check(bufnr)
    local remaining = vim.diagnostic.get(bufnr)
    for _, diagnostic in ipairs(remaining) do
      assert_true(not diagnostic.message:find("Duplicate request name", 1, true))
      assert_true(not diagnostic.message:find("request reference", 1, true))
    end
    vim.api.nvim_buf_delete(bufnr, { force = true })
  end)
end)
