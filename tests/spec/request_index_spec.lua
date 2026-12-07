local Document = require("nuntio.parser.document")
local RequestIndex = require("nuntio.parser.request_index")
local RequestVars = require("nuntio.parser.request_vars")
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
