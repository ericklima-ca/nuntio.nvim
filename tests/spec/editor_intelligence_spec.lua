local CodeActions = require("nuntio.lsp.code_actions")
local Completion = require("nuntio.lsp.completion")
local Diagnostics = require("nuntio.lsp.diagnostics")
local Document = require("nuntio.parser.document")
local RequestId = require("nuntio.request_id")
local Sources = require("nuntio.lsp.sources")
local Store = require("nuntio.store")

local function new_buf(lines)
  local buf = vim.api.nvim_create_buf(false, true)
  vim.api.nvim_set_option_value("filetype", "http", { buf = buf })
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, lines)
  return buf
end

local function set_line(buf, lnum, text)
  vim.api.nvim_buf_set_lines(buf, lnum, lnum + 1, false, { text })
end

--- Record a response under the strict semantic identity of `blocks[idx]`.
local function record(buf, idx, body, headers, extra)
  local lines = vim.api.nvim_buf_get_lines(buf, 0, -1, false)
  local blocks = Document.parse_document(lines)
  local block = blocks[idx]
  local ok, json = pcall(vim.json.decode, body)
  local resp = vim.tbl_extend("force", {
    id = Store.next_id(),
    status = 200,
    time = 87,
    headers = headers or { ["Content-Type"] = "application/json" },
    body = body,
    raw_body = body,
    json = ok and json or nil,
    url = block.url,
    request_ref = RequestId.from_block(block, buf, blocks),
  }, extra or {})
  Store.add_response(resp, { method = block.method, url = block.url, headers = {}, body = "" })
  return resp
end

--- Complete at the end of line `lnum` (or at `col`) and index items by label.
local function complete(buf, lnum, col)
  local line = vim.api.nvim_buf_get_lines(buf, lnum, lnum + 1, false)[1] or ""
  local res = Completion.get_completions(buf, lnum, col or #line)
  local by_label = {}
  for _, item in ipairs(res.items) do by_label[item.label] = item end
  return by_label, res.items
end

local function edit_text(item)
  return item.textEdit and item.textEdit.newText or item.insertText
end

describe("Editor intelligence: response-aware assertion completion", function()
  Store.clear_history()
  local buf = new_buf({
    "### Products",
    "# @name products",
    "# @assert ",
    "GET https://api.test/products?q=salonpas",
    "Accept: application/json",
    "",
  })
  record(buf, 1, vim.json.encode({
    itens = { { id_material = "1", nome_produto = "Salonpas", preco = 9.5, confianca = "alta" } },
    total = 206,
    session_token = "s3cr3t",
  }), { ["Content-Type"] = "application/json", ["X-Request-Id"] = "req-1" })

  it("suggests assertion subjects", function()
    local items = complete(buf, 2)
    for _, subject in ipairs({ "status", "header", "body", "duration" }) do
      assert_not_nil(items[subject], "should suggest " .. subject)
    end
  end)

  it("completes JSONPath properties with types from the latest response", function()
    set_line(buf, 2, "# @assert body $.itens[0].")
    local items = complete(buf, 2)
    assert_not_nil(items["nome_produto"], "should suggest nome_produto")
    assert_equal(edit_text(items["nome_produto"]), ".nome_produto")
    assert_true(items["preco"].detail:find("number", 1, true) ~= nil, "preco should be typed as number")
    assert_true(items["nome_produto"].detail:find("string", 1, true) ~= nil, "nome_produto should be typed as string")
    -- replacement starts at the `.` separator
    local start = items["preco"].textEdit.range.start.character
    assert_equal(start, #"# @assert body $.itens[0]")
  end)

  it("offers root paths as complete `$.key` edits after `body `", function()
    set_line(buf, 2, "# @assert body ")
    local items = complete(buf, 2)
    assert_equal(edit_text(items["total"]), "$.total")
    assert_equal(items["total"].textEdit.range.start.character, #"# @assert body ")
    assert_not_nil(items["contains"], "raw body operators remain available")

    set_line(buf, 2, "# @assert body $")
    items = complete(buf, 2)
    assert_equal(edit_text(items["itens"]), "$.itens")
    assert_equal(items["itens"].textEdit.range.start.character, #"# @assert body ")
  end)

  it("masks sensitive values in previews", function()
    set_line(buf, 2, "# @assert body ")
    local items = complete(buf, 2)
    assert_true(items["session_token"].detail:find("[masked]", 1, true) ~= nil, "token preview should be masked")
    assert_true(items["session_token"].detail:find("s3cr3t", 1, true) == nil, "secret must not leak")
  end)

  it("suggests type-aware operators and the observed value", function()
    set_line(buf, 2, "# @assert body $.total ")
    local items = complete(buf, 2)
    assert_not_nil(items[">="], "numbers get comparison operators")
    assert_nil(items["matches"], "numbers do not get pattern operators")

    set_line(buf, 2, "# @assert body $.itens[0].nome_produto ")
    items = complete(buf, 2)
    assert_not_nil(items["matches"], "strings get pattern operators")
    assert_nil(items[">="], "strings do not get numeric comparisons")

    set_line(buf, 2, "# @assert body $.total == ")
    items = complete(buf, 2)
    assert_not_nil(items["206"], "should suggest the observed value")

    set_line(buf, 2, "# @assert body $.itens[0].nome_produto == ")
    items = complete(buf, 2)
    assert_not_nil(items['"Salonpas"'], "string literals are quoted")

    set_line(buf, 2, "# @assert body $.session_token == ")
    items = complete(buf, 2)
    assert_nil(items['"s3cr3t"'], "sensitive values are never suggested")

    set_line(buf, 2, "# @assert status == ")
    items = complete(buf, 2)
    assert_not_nil(items["200"], "should suggest the observed status")
  end)

  it("suggests response header names", function()
    set_line(buf, 2, "# @assert header ")
    local items = complete(buf, 2)
    assert_not_nil(items["X-Request-Id"], "should suggest headers from the latest response")
    assert_true(items["X-Request-Id"].detail:find("req-1", 1, true) ~= nil, "should preview the header value")
    assert_not_nil(items["ETag"], "should still suggest common response headers")
  end)

  it("uses strict semantic identity: an edited request has no response", function()
    set_line(buf, 3, "GET https://api.test/products?q=other")
    set_line(buf, 2, "# @assert body $.")
    local _, list = complete(buf, 2)
    assert_equal(#list, 0, "no structural suggestions for a request that was never executed")
    set_line(buf, 3, "GET https://api.test/products?q=salonpas")
  end)

  vim.api.nvim_buf_delete(buf, { force = true })
  Store.clear_history()
end)

describe("Editor intelligence: response-aware chaining completion", function()
  Store.clear_history()
  local buf = new_buf({
    "### Login",
    "# @name auth",
    "POST https://api.test/login",
    "Content-Type: application/json",
    "",
    "{}",
    "",
    "### Profile",
    "GET https://api.test/me",
    "Authorization: Bearer {{auth.response.body.$.",
    "",
  })
  record(buf, 1, vim.json.encode({ access_token = "abc", expires_in = 3600 }), {
    ["Content-Type"] = "application/json",
    ["X-RateLimit-Remaining"] = "99",
  })

  it("completes the actual response structure of a referenced request", function()
    local items = complete(buf, 9)
    assert_not_nil(items["access_token"], "should suggest access_token")
    assert_not_nil(items["expires_in"], "should suggest expires_in")
    assert_true(items["access_token"].detail:find("[masked]", 1, true) ~= nil, "token value should be masked")
    assert_true(items["expires_in"].detail:find("3600", 1, true) ~= nil, "should preview non-sensitive values")
  end)

  it("supports the implicit-root form `body.<key>`", function()
    set_line(buf, 9, "Authorization: Bearer {{auth.response.body.acc")
    local items = complete(buf, 9)
    assert_equal(edit_text(items["access_token"]), ".access_token")
    assert_equal(items["access_token"].textEdit.range.start.character, #"Authorization: Bearer {{auth.response.body")
  end)

  it("completes response header names and reference targets", function()
    set_line(buf, 9, "X-Remaining: {{auth.response.headers.")
    local items = complete(buf, 9)
    assert_not_nil(items["X-RateLimit-Remaining"], "should suggest response headers")

    set_line(buf, 9, "X-Remaining: {{auth.response.")
    items = complete(buf, 9)
    assert_not_nil(items["body.$."], "should suggest body target")
    assert_not_nil(items["headers."], "should suggest headers target")
  end)

  it("never guesses an ambiguous reference", function()
    local amb = new_buf({
      "### A",
      "# @name dup",
      "GET https://api.test/a",
      "",
      "### B",
      "# @name dup",
      "GET https://api.test/b",
      "",
      "### C",
      "GET https://api.test/c?x={{dup.response.body.$.",
    })
    local items = complete(amb, 9)
    for label in pairs(items) do
      assert_true(label:find("dup", 1, true) == nil or label:find("response", 1, true) == nil,
        "ambiguous names must not produce response suggestions (got " .. label .. ")")
    end
    vim.api.nvim_buf_delete(amb, { force = true })
  end)

  vim.api.nvim_buf_delete(buf, { force = true })
  Store.clear_history()
end)

describe("Editor intelligence: headers, query parameters and snippets", function()
  Store.clear_history()
  local buf = new_buf({
    "### Search",
    "GET https://api.test/products?store=001&page=1",
    "X-Tenant: acme",
    "X-Api-Key: literal-secret-value",
    "Authorization: Bearer {{token}}",
    "",
    "### Details",
    "GET https://api.test/products/1",
    "Content-Type: application/json",
    "",
    "",
  })

  it("completes common header values with text edits", function()
    set_line(buf, 9, "Cache-Control: ")
    local items = complete(buf, 9)
    assert_not_nil(items["no-cache"], "should suggest no-cache")
    assert_equal(items["no-cache"].textEdit.range.start.character, #"Cache-Control: ")

    set_line(buf, 9, "Prefer: ret")
    items = complete(buf, 9)
    assert_not_nil(items["return=representation"], "should suggest Prefer values")
    assert_equal(items["return=representation"].textEdit.range.start.character, #"Prefer: ")
  end)

  it("suggests header values already used in the document", function()
    set_line(buf, 9, "X-Tenant: ")
    local items = complete(buf, 9)
    assert_not_nil(items["acme"], "should suggest the document value")

    set_line(buf, 9, "Authorization: ")
    items = complete(buf, 9)
    assert_not_nil(items["Bearer {{token}}"], "templated credentials are suggested")
    assert_not_nil(items["Bearer "], "auth schemes remain available")

    set_line(buf, 9, "X-Api-Key: ")
    items = complete(buf, 9)
    assert_nil(items["literal-secret-value"], "literal secrets are never suggested")
  end)

  it("discovers custom header names and skips present singletons", function()
    set_line(buf, 9, "X")
    local items = complete(buf, 9)
    assert_not_nil(items["X-Tenant"], "should discover X-Tenant")
    assert_true(items["X-Tenant"].detail:find("this document", 1, true) ~= nil, "should explain the origin")
    assert_nil(items["Content-Type"], "Content-Type is already set in this request")
    assert_not_nil(items["Accept"], "standard headers are still offered")
  end)

  it("completes query parameter names and values from documents and history", function()
    Store.add_response({ id = Store.next_id(), status = 200, headers = {}, body = "", url = "https://api.test/products?size=50&api_key=zzz" },
      { method = "GET", url = "https://api.test/products?size=50&api_key=zzz", headers = {}, body = "" })

    set_line(buf, 7, "GET https://api.test/products/1?")
    local items = complete(buf, 7)
    assert_equal(edit_text(items["store"]), "store=")
    assert_not_nil(items["size"], "should suggest parameters from sent requests")

    set_line(buf, 7, "GET https://api.test/products/1?store=")
    items = complete(buf, 7)
    assert_not_nil(items["001"], "should suggest the document value")

    set_line(buf, 7, "GET https://api.test/products/1?api_key=")
    items = complete(buf, 7)
    assert_nil(items["zzz"], "sensitive parameter values are never suggested")
    set_line(buf, 7, "GET https://api.test/products/1")
  end)

  it("offers request snippets that parse as valid LSP snippets", function()
    set_line(buf, 9, "### New request")
    local items = complete(buf, 10, 0)
    for _, sn in ipairs(Sources.request_snippets) do
      local item = items[sn.name]
      assert_not_nil(item, "should offer " .. sn.name)
      assert_equal(item.insertTextFormat, 2)
      local grammar_ok, grammar = pcall(require, "vim.lsp._snippet_grammar")
      if grammar_ok and grammar.parse then
        local ok, ast = pcall(grammar.parse, item.insertText)
        assert_true(ok and ast ~= nil, "snippet should parse: " .. sn.name)
        assert_true(vim.inspect(ast):find("{{", 1, true) ~= nil, "snippet keeps template braces")
      else
        local ok, text = pcall(vim.lsp.util.parse_snippet, item.insertText)
        assert_true(ok, "snippet should parse: " .. sn.name)
        assert_true(text:find("{{", 1, true) ~= nil, "snippet keeps template braces")
      end
    end

    set_line(buf, 9, "")
    items = complete(buf, 10, 0)
    assert_nil(items["req:json"], "snippets are not offered inside a request body")
  end)

  vim.api.nvim_buf_delete(buf, { force = true })
  Store.clear_history()
end)

describe("Editor intelligence: header diagnostics and quick fixes", function()
  local function diags(buf)
    Diagnostics.check(buf)
    local out = {}
    for _, d in ipairs(vim.diagnostic.get(buf)) do
      if d.code then out[#out + 1] = d end
    end
    return out
  end

  it("flags repeated singleton headers but not list headers", function()
    local buf = new_buf({
      "### Dup",
      "POST https://api.test/items",
      "Content-Type: application/json",
      "Accept: application/json",
      "Accept: text/plain",
      "content-type: text/plain",
      "",
      "{}",
    })
    local found = diags(buf)
    assert_equal(#found, 1, "only the singleton header is flagged")
    assert_equal(found[1].code, "duplicate-header")
    assert_equal(found[1].lnum, 5)
    assert_true(found[1].message:find("line 3", 1, true) ~= nil, "should point at the first occurrence")

    local actions = CodeActions.get_code_actions(buf, 5)
    local remove
    for _, a in ipairs(actions) do
      if a.title:find("Remove duplicate", 1, true) then remove = a end
    end
    assert_not_nil(remove, "should offer removal")
    vim.api.nvim_buf_delete(buf, { force = true })
  end)

  it("hints at JSON bodies without Content-Type and inserts it", function()
    local buf = new_buf({
      "### Create",
      "POST https://api.test/items",
      "Accept: application/json",
      "",
      '{"name": "x"}',
    })
    local found = diags(buf)
    assert_equal(#found, 1)
    assert_equal(found[1].code, "missing-content-type")
    assert_equal(found[1].severity, vim.diagnostic.severity.HINT)

    local fix
    for _, a in ipairs(CodeActions.get_code_actions(buf, 1)) do
      if a.title:find("Content-Type", 1, true) then fix = a end
    end
    assert_not_nil(fix, "should offer the quick fix")
    local edit = fix.edit.changes[vim.uri_from_bufnr(buf)][1]
    assert_equal(edit.range.start.line, 3, "inserted after the last header")
    vim.lsp.util.apply_text_edits({ edit }, buf, "utf-8")
    local lines = vim.api.nvim_buf_get_lines(buf, 0, -1, false)
    assert_equal(lines[4], "Content-Type: application/json")
    assert_equal(#diags(buf), 0, "hint disappears once fixed")
    vim.api.nvim_buf_delete(buf, { force = true })
  end)

  it("respects Content-Type inherited from a Shared block", function()
    local buf = new_buf({
      "### Shared",
      "Content-Type: application/json",
      "",
      "### Create",
      "POST https://api.test/items",
      "",
      '{"name": "x"}',
    })
    assert_equal(#diags(buf), 0)
    vim.api.nvim_buf_delete(buf, { force = true })
  end)
end)
