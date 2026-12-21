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

describe("Editor intelligence: request presets", function()
  local function accept(buf, item)
    local range = item.textEdit.range
    vim.api.nvim_buf_set_text(buf, range.start.line, range.start.character,
      range["end"].line, range["end"].character, { "" })
    vim.api.nvim_buf_call(buf, function()
      vim.api.nvim_win_set_cursor(0, { range.start.line + 1, range.start.character })
      vim.snippet.expand(item.textEdit.newText)
      vim.snippet.stop()
    end)
    return Document.parse_document(vim.api.nvim_buf_get_lines(buf, 0, -1, false))[1]
  end

  it("completes explicit req: prefixes and creates both request presets", function()
    local cases = {
      { id = "chat-completions", url = "/v1/chat/completions", body_key = "messages" },
      { id = "responses", url = "/v1/responses", body_key = "input" },
    }
    for _, case in ipairs(cases) do
      local buf = new_buf({ "req:" })
      local item = complete(buf, 0)["req:" .. case.id]
      assert_not_nil(item)
      assert_equal(item.insertTextFormat, 2)
      assert_equal(item.textEdit.range["end"].character, 4)
      local request = accept(buf, item)
      assert_equal(request.method, "POST")
      assert_equal(request.url, "{{openaiBaseUrl}}" .. case.url)
      assert_equal(request.headers["Content-Type"], "application/json")
      assert_nil(request.headers.Authorization)
      assert_not_nil(vim.fn.join(vim.api.nvim_buf_get_lines(buf, 0, -1, false), "\n")
        :find("# Authorization: Bearer {{openaiToken}}", 1, true))
      local body = vim.json.decode(request.body)
      assert_equal(body.model, "{{openaiModel}}")
      assert_not_nil(body[case.body_key])
      vim.api.nvim_buf_delete(buf, { force = true })
    end
  end)

  it("fills an empty body without editing the URL or headers", function()
    local cases = {
      { "{{baseUrl}}/chat/completions/?x=1#fragment", "Chat Completions", "messages" },
      { "https://local.test/proxy/v1/responses?x=1", "Responses", "input" },
      { "{{baseUrl}}/responses", "Responses", "input" },
    }
    for _, case in ipairs(cases) do
      local buf = new_buf({ "POST " .. case[1], "X-Keep: yes", "", "  ", "### Next", "GET https://local.test" })
      assert_nil(complete(buf, 2)["Fill " .. case[2] .. " body"], "preserve header separator")
      local item = complete(buf, 3)["Fill " .. case[2] .. " body"]
      assert_not_nil(item)
      local request = accept(buf, item)
      assert_equal(request.url, case[1])
      assert_equal(request.headers["X-Keep"], "yes")
      assert_not_nil(vim.json.decode(request.body)[case[3]])
      assert_equal(vim.api.nvim_buf_get_lines(buf, -3, -2, false)[1], "### Next")
      vim.api.nvim_buf_delete(buf, { force = true })
    end
  end)

  it("suppresses body presets outside eligible empty bodies", function()
    local cases = {
      { "GET https://local.test/v1/responses", "", "" },
      { "POST https://local.test/v1/responses/123", "", "" },
      { "POST https://local.test/another/responses", "", "" },
      { "POST https://local.test/other?next=/v1/responses", "", "" },
      { "POST https://local.test/v1/responses", "", "", "{}" },
      { "POST https://local.test/v1/responses", "", "", "< ./payload.json" },
    }
    for _, lines in ipairs(cases) do
      local buf = new_buf(lines)
      assert_nil(complete(buf, 2)["Fill Responses body"])
      vim.api.nvim_buf_delete(buf, { force = true })
    end
  end)
end)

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
    local blocks = Document.parse_document(vim.api.nvim_buf_get_lines(buf, 0, -1, false))
    local ref = RequestId.from_block(blocks[2], buf, blocks)
    Store.add_response({ id = Store.next_id(), status = 200, headers = {}, body = "", request_ref = ref,
      url = "https://api.test/products?size=50&api_key=zzz" },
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

---------------------------------------------------------------------------
-- Review follow-ups: secrets, scoping, ranges, literals, precedence, encoding
---------------------------------------------------------------------------

local Assertions = require("nuntio.assertions")
local JsonCompletion = require("nuntio.parser.json_completion")
local Position = require("nuntio.lsp.position")
local Sensitive = require("nuntio.sensitive")
local UsageIndex = require("nuntio.lsp.usage_index")

--- Apply the completion item labelled `label` and return the resulting line.
local function accept(buf, lnum, col, label)
  local line = vim.api.nvim_buf_get_lines(buf, lnum, lnum + 1, false)[1] or ""
  local res = Completion.get_completions(buf, lnum, col or #line)
  for _, item in ipairs(res.items) do
    if item.label == label then
      assert_not_nil(item.textEdit, "item should carry a text edit: " .. label)
      vim.lsp.util.apply_text_edits({ item.textEdit }, buf, "utf-8")
      return vim.api.nvim_buf_get_lines(buf, lnum, lnum + 1, false)[1]
    end
  end
  error("completion item not found: " .. label)
end

describe("Editor intelligence: shared sensitive-data detection", function()
  it("normalizes separators, camelCase and percent-encoding", function()
    for _, name in ipairs({ "api_key", "api-key", "apiKey", "api%5Fkey", "passwd", "session", "sessionId", "X-Api-Key", "pin" }) do
      assert_true(Sensitive.is_sensitive_name(name), name .. " should be sensitive")
    end
    for _, name in ipairs({ "shipping", "spinner", "monkey", "nome_produto", "page", "preco" }) do
      assert_true(not Sensitive.is_sensitive_name(name), name .. " should not be sensitive")
    end
  end)

  it("accepts only fully templated credentials", function()
    assert_true(Sensitive.is_template_only("Bearer {{token}}"))
    assert_true(Sensitive.is_template_only("{{auth.response.body.$.access_token}}"))
    assert_true(not Sensitive.is_template_only("session=literal-secret; tenant={{tenant}}"), "mixed literal")
    assert_true(not Sensitive.is_template_only("Bearer {{token}}abc"), "literal suffix")
    assert_true(not Sensitive.is_template_only("Bearer abc"), "plain literal")
    assert_true(not Sensitive.is_template_only("{{not a var}}"), "invalid template body")
    assert_true(not Sensitive.is_safe_usage_value("X-Trace", "eyJhbGciOi.eyJzdWIi.c2ln"), "JWT under a neutral name")
  end)

  it("masks the same keys in filter completion and assertion completion", function()
    local body = vim.json.encode({ passwd = "p-secret", apikey = "k-secret", session = { value = "s-secret" }, ok = "visible" })
    local tree = JsonCompletion.get_tree(body, "sensitive-consistency")
    local result = JsonCompletion.complete({ tree = tree, expression = "$.", cursor_col = 2 })
    local previews = {}
    for _, c in ipairs(result.candidates) do previews[c.label] = c.preview end
    assert_equal(previews.passwd, "[masked]")
    assert_equal(previews.apikey, "[masked]")
    assert_true(previews.ok:find("visible", 1, true) ~= nil)
    local nested = JsonCompletion.complete({ tree = tree, expression = "$.session.", cursor_col = 10 })
    assert_equal(nested.candidates[1].preview, "[masked]", "ancestor key masks descendants")
  end)
end)

describe("Editor intelligence: workspace and origin scoping", function()
  local root_a = vim.fn.tempname()
  local root_b = vim.fn.tempname()
  vim.fn.mkdir(root_a .. "/.git", "p")
  vim.fn.mkdir(root_b .. "/.git", "p")

  local function named_buf(path, lines)
    local buf = new_buf(lines)
    vim.api.nvim_buf_set_name(buf, path)
    return buf
  end

  local current = named_buf(root_a .. "/current.http", {
    "### Edit",
    "GET https://api.a.test/items",
    "",
  })
  local sibling = named_buf(root_a .. "/sub/other.http", {
    "### Same origin",
    "GET https://api.a.test/orders?region=north",
    "X-Tenant: tenant-a",
    "Cookie: session=literal-secret; tenant={{tenant}}",
    "",
    "### Other origin",
    "GET https://api.other.test/things?region=south",
    "X-Tenant: tenant-other",
    "",
  })
  local foreign = named_buf(root_b .. "/foreign.http", {
    "### Another project",
    "GET https://api.a.test/x?region=west",
    "X-Foreign-Header: from-b",
    "",
  })

  it("scopes header names to the workspace", function()
    set_line(current, 2, "X")
    local items = complete(current, 2)
    assert_not_nil(items["X-Tenant"], "sibling file in the same workspace contributes")
    assert_nil(items["X-Foreign-Header"], "another workspace never contributes")
  end)

  it("scopes header values to the request's API origin", function()
    set_line(current, 2, "X-Tenant: ")
    local items = complete(current, 2)
    assert_not_nil(items["tenant-a"], "same origin value")
    assert_nil(items["tenant-other"], "values for another API origin are not offered")

    set_line(current, 2, "Cookie: ")
    items = complete(current, 2)
    assert_nil(items["session=literal-secret; tenant={{tenant}}"], "mixed literal credentials are never offered")
  end)

  it("scopes query values to origin and workspace", function()
    set_line(current, 2, "")
    set_line(current, 1, "GET https://api.a.test/items?region=")
    local items = complete(current, 1)
    assert_not_nil(items["north"], "same origin")
    assert_nil(items["south"], "other origin")
    assert_nil(items["west"], "other workspace")
  end)

  it("derives concrete origins only", function()
    assert_equal(UsageIndex.origin_of("https://API.a.test:8443/x?y=1"), "https://api.a.test:8443")
    assert_nil(UsageIndex.origin_of("{{ baseUrl }}/products"), "a variable name is not an origin")
    assert_nil(UsageIndex.origin_of("https://{{host}}/x"), "templated authority")
    assert_nil(UsageIndex.origin_of("/relative"))
    local scope = { doc_vars = { BASE = "{{HOST}}/v1", HOST = "https://Api.Test" }, env = function() return {} end }
    assert_equal(UsageIndex.resolve_origin({ url = "{{BASE}}/products", variables = {} }, scope), "https://api.test")
    assert_nil(UsageIndex.resolve_origin({ url = "{{MISSING}}/products", variables = {} }, scope))
  end)

  for _, b in ipairs({ current, sibling, foreign }) do vim.api.nvim_buf_delete(b, { force = true }) end
  vim.fn.delete(root_a, "rf")
  vim.fn.delete(root_b, "rf")
end)

describe("Editor intelligence: sent-request history hardening", function()
  Store.clear_history()
  local buf = new_buf({
    "### Search",
    "GET https://api.test/search?size=50&q={{term}}&api%5Fkey=literal",
    "",
    "### Edit",
    "GET https://api.test/search?",
    "",
  })
  local blocks = Document.parse_document(vim.api.nvim_buf_get_lines(buf, 0, -1, false))
  Store.add_response({
    id = Store.next_id(), status = 200, headers = {}, body = "",
    request_ref = RequestId.from_block(blocks[1], buf, blocks),
    url = "https://api.test/search?size=50&q=resolved-secret&api%5Fkey=literal",
  }, { method = "GET", url = "https://api.test/search?size=50&q=resolved-secret&api%5Fkey=literal", headers = {}, body = "" })

  it("reuses literal values but never resolved template values", function()
    set_line(buf, 4, "GET https://api.test/search?q=")
    local items = complete(buf, 4)
    assert_nil(items["resolved-secret"], "a resolved {{term}} must not resurface")
    set_line(buf, 4, "GET https://api.test/search?size=")
    items = complete(buf, 4)
    assert_not_nil(items["50"], "literal values are reused")
  end)

  it("decodes percent-encoded names before sensitivity checks", function()
    set_line(buf, 4, "GET https://api.test/search?api_key=")
    local items = complete(buf, 4)
    assert_nil(items["literal"], "api%5Fkey is api_key")
  end)

  vim.api.nvim_buf_delete(buf, { force = true })
  Store.clear_history()
end)

describe("Editor intelligence: full-token replacement", function()
  Store.clear_history()
  local buf = new_buf({
    "### Login",
    "# @name auth",
    "POST https://api.test/login",
    "",
    "### Search",
    "# @name search",
    "# @assert body $.total == 1",
    "GET https://api.test/search?store=001&page=2",
    "Accept: text/html",
    "",
    "### Scratch",
    "GET https://api.test/search?store=001&page=2",
    "Content-Type: application/xml",
    "X-Token: {{auth.response.body.$.access_token}}",
    "",
  })
  record(buf, 1, vim.json.encode({ access_token = "abc", expires_in = 3600 }))
  record(buf, 2, vim.json.encode({ total = 206, totalPages = 21 }))
  local ASSERT, REQUEST, HEADER, TOKEN = 6, 11, 12, 13

  it("replaces a whole header value when completing mid-token", function()
    assert_equal(accept(buf, HEADER, #"Content-Type: applica", "application/json"), "Content-Type: application/json")
  end)

  it("keeps header parameters after `;`", function()
    set_line(buf, HEADER, "Content-Type: application/xml; charset=utf-8")
    assert_equal(accept(buf, HEADER, #"Content-Type: appl", "application/json"), "Content-Type: application/json; charset=utf-8")
  end)

  it("replaces only the query value under the cursor", function()
    set_line(buf, REQUEST, "GET https://api.test/search?store=0x1&page=2")
    assert_equal(accept(buf, REQUEST, #"GET https://api.test/search?store=0", "001"), "GET https://api.test/search?store=001&page=2")
  end)

  it("keeps an existing `=value` when completing a query name", function()
    set_line(buf, REQUEST, "GET https://api.test/search?stx=001&page=2")
    assert_equal(accept(buf, REQUEST, #"GET https://api.test/search?st", "store"), "GET https://api.test/search?store=001&page=2")
  end)

  it("replaces whole JSONPath keys in assertions and chaining", function()
    set_line(buf, ASSERT, "# @assert body $.totalXX == 1")
    assert_equal(accept(buf, ASSERT, #"# @assert body $.tot", "totalPages"), "# @assert body $.totalPages == 1")
    set_line(buf, TOKEN, "X-Token: {{auth.response.body.$.accXX}}")
    assert_equal(accept(buf, TOKEN, #"X-Token: {{auth.response.body.$.acc", "access_token"), "X-Token: {{auth.response.body.$.access_token}}")
  end)

  it("replaces whole assertion tokens and the expected value", function()
    set_line(buf, ASSERT, "# @assert bo $.total == 1")
    assert_equal(accept(buf, ASSERT, #"# @assert b", "body"), "# @assert body $.total == 1")
    set_line(buf, ASSERT, "# @assert body $.total == 999")
    assert_equal(accept(buf, ASSERT, #"# @assert body $.total == ", "206"), "# @assert body $.total == 206")
  end)

  it("does not duplicate a reference path that already continues", function()
    set_line(buf, TOKEN, "X-Token: {{auth.response.bo.$.access_token}}")
    assert_equal(accept(buf, TOKEN, #"X-Token: {{auth.response.bo", "body.$."), "X-Token: {{auth.response.body.$.access_token}}")
  end)

  vim.api.nvim_buf_delete(buf, { force = true })
  Store.clear_history()
end)

describe("Editor intelligence: assertion literals match runtime semantics", function()
  local samples = {
    { "quotes", [[{"v": "Hello \"World\""}]] },
    { "backslash", [[{"v": "C:\\path\\file"}]] },
    { "newline", [[{"v": "line1\nline2"}]] },
    { "unicode", [[{"v": "ação 日本 😀"}]] },
    { "escaped unicode", [[{"v": "\u00e7\u00e3o"}]] },
    { "slash", [[{"v": "application/json"}]] },
    { "true", [[{"v": true}]] },
    { "false", [[{"v": false}]] },
    { "null", [[{"v": null}]] },
    { "integer", [[{"v": 3600}]] },
    { "negative", [[{"v": -42}]] },
    { "float", [[{"v": 0.30000000000000004}]] },
    { "exponent", [[{"v": 1.5e300}]] },
    { "empty", [[{"v": ""}]] },
  }

  for _, sample in ipairs(samples) do
    it("round-trips " .. sample[1] .. " through completion, parse and evaluate", function()
      Store.clear_history()
      local buf = new_buf({
        "### Literal",
        "# @assert body $.v == ",
        "GET https://api.test/literal",
        "",
      })
      local resp = record(buf, 1, sample[2])
      local _, list = complete(buf, 1)
      local suggestion
      for _, item in ipairs(list) do
        if item.detail == "Observed in latest response" then suggestion = item end
      end
      assert_not_nil(suggestion, "an observed value should be suggested")
      vim.lsp.util.apply_text_edits({ suggestion.textEdit }, buf, "utf-8")
      local line = vim.api.nvim_buf_get_lines(buf, 1, 2, false)[1]
      local expr = line:match("@assert%s+(.*)$")
      local assertion, err = Assertions.parse(expr)
      assert_not_nil(assertion, err)
      local ok, _, msg = Assertions.evaluate(assertion, resp)
      assert_true(ok, "generated assertion must pass against its own response: " .. expr .. " " .. tostring(msg))
      vim.api.nvim_buf_delete(buf, { force = true })
      Store.clear_history()
    end)
  end

  it("keeps legacy literals that are not valid JSON strings", function()
    local a = Assertions.parse([[body $.path == "C:\path"]])
    assert_equal(a.expected, [[C:\path]])
    a = Assertions.parse([[body $.v == 'single "quoted"']])
    assert_equal(a.expected, [[single "quoted"]])
  end)
end)

describe("Editor intelligence: template contexts take precedence in assertions", function()
  Store.clear_history()
  local buf = new_buf({
    "@product_id = 42",
    "",
    "### Login",
    "# @name auth",
    "POST https://api.test/login",
    "",
    "### Product",
    "# @assert body $.id == {{product_",
    "GET https://api.test/products/1",
    "",
  })
  record(buf, 1, vim.json.encode({ access_token = "abc", user_id = 7 }))

  it("runs variable completion inside an assertion value", function()
    local items = complete(buf, 7)
    assert_not_nil(items["product_id"], "document variables are completed inside # @assert")
    assert_nil(items["=="], "assertion operators do not hijack template contexts")
  end)

  it("runs chaining completion inside an assertion value", function()
    set_line(buf, 7, "# @assert body $.id == {{auth.response.body.$.")
    local items = complete(buf, 7)
    assert_not_nil(items["user_id"], "chained response structure is completed")
  end)

  vim.api.nvim_buf_delete(buf, { force = true })
  Store.clear_history()
end)

describe("Editor intelligence: LSP position encoding", function()
  it("converts UTF-16 code units and UTF-8 bytes", function()
    local line = "q=ação😀x"
    -- "ç" and "ã" are 2 bytes / 1 unit, "😀" is 4 bytes / 2 units
    assert_equal(Position.to_byte(line, 4, "utf-16"), 5)
    assert_equal(Position.from_byte(line, 7, "utf-16"), 5)
    assert_equal(Position.from_byte(line, #line, "utf-16"), 9)
    assert_equal(Position.to_byte(line, 9, "utf-16"), #line)
    assert_equal(Position.to_byte(line, 7, "utf-8"), 7)
  end)

  --- Request completion through a real client and apply the chosen item.
  local function client_accept(client, buf, lnum, byte_col, label)
    local line = vim.api.nvim_buf_get_lines(buf, lnum, lnum + 1, false)[1]
    local params = {
      textDocument = { uri = vim.uri_from_bufnr(buf) },
      position = { line = lnum, character = Position.from_byte(line, byte_col, client.offset_encoding) },
    }
    local result
    local function handler(err, res)
      assert_nil(err)
      result = res
    end
    -- Neovim 0.11 made `request` a method; earlier releases expose a closure
    if vim.fn.has("nvim-0.11") == 1 then
      client:request("textDocument/completion", params, handler, buf)
    else
      client.request("textDocument/completion", params, handler, buf)
    end
    assert_true(vim.wait(2000, function() return result ~= nil end, 10), "completion response")
    for _, item in ipairs(result.items or result) do
      if item.label == label then
        vim.lsp.util.apply_text_edits({ item.textEdit }, buf, client.offset_encoding)
        return vim.api.nvim_buf_get_lines(buf, lnum, lnum + 1, false)[1]
      end
    end
    error("item not returned by the server: " .. label)
  end

  local lines = {
    "### Search",
    "GET https://api.test/products?q=ação&size=20",
    "X-Note: café 😀 {{$uuid}}",
    "",
    "### Edit",
    "GET https://api.test/products?q=ação&si",
    "Cache-Control: no-ca",
    "",
  }

  local function check(client, buf)
    local got = client_accept(client, buf, 5, #lines[6], "size")
    assert_equal(got, "GET https://api.test/products?q=ação&size=")
    got = client_accept(client, buf, 6, #"Cache-Control: no-ca", "no-cache")
    assert_equal(got, "Cache-Control: no-cache")
    -- Multibyte text (including a surrogate pair) before the cursor
    vim.api.nvim_buf_set_lines(buf, 5, 6, false, { "GET https://api.test/products?note=😀ação&size=2" })
    got = client_accept(client, buf, 5, #"GET https://api.test/products?note=😀ação&size=", "20")
    assert_equal(got, "GET https://api.test/products?note=😀ação&size=20")
  end

  local function stop(client)
    if vim.fn.has("nvim-0.11") == 1 then client:stop(true) else client.stop(true) end
  end

  it("negotiates UTF-8 with Nuntio's own client and edits multibyte lines correctly", function()
    local buf = new_buf(lines)
    vim.api.nvim_buf_set_name(buf, vim.fn.tempname() .. "-utf8.http")
    local client_id = require("nuntio.lsp").attach(buf)
    assert_not_nil(client_id)
    local client = vim.lsp.get_client_by_id(client_id)
    assert_equal(client.offset_encoding, "utf-8")
    assert_equal(client.server_capabilities.positionEncoding, "utf-8")
    check(client, buf)
    stop(client)
    vim.api.nvim_buf_delete(buf, { force = true })
  end)

  it("falls back to UTF-16 for clients that do not request UTF-8", function()
    local buf = new_buf(lines)
    vim.api.nvim_buf_set_name(buf, vim.fn.tempname() .. "-utf16.http")
    local client_id = vim.lsp.start({
      name = "nuntio-lsp-utf16-test",
      cmd = require("nuntio.lsp.server").create_server(),
      root_dir = vim.fn.tempname(),
      bufnr = buf,
    })
    local client = vim.lsp.get_client_by_id(client_id)
    assert_true(vim.wait(2000, function() return client.initialized or client.server_capabilities ~= nil end, 10))
    assert_equal(client.offset_encoding, "utf-16")
    assert_equal(client.server_capabilities.positionEncoding, "utf-16")
    -- Cursor after "ação": byte and UTF-16 columns differ by two here
    check(client, buf)
    stop(client)
    vim.api.nvim_buf_delete(buf, { force = true })
  end)
end)

describe("Editor intelligence: base-URL variables resolve per document", function()
  local root = vim.fn.tempname()
  vim.fn.mkdir(root .. "/.git", "p")
  local function named_buf(path, lines)
    local buf = new_buf(lines)
    vim.api.nvim_buf_set_name(buf, path)
    return buf
  end

  local dev = named_buf(root .. "/development.http", {
    "@BASE = https://dev.example.com",
    "",
    "### Products",
    "GET {{BASE}}/products?channel=dev-channel",
    "X-Tenant: development-tenant",
    "",
  })
  local staging = named_buf(root .. "/staging.http", {
    "@BASE = https://prod.example.com/api",
    "",
    "### Products",
    "GET {{BASE}}/products?channel=prod-channel",
    "X-Tenant: production-tenant-shared",
    "",
  })
  local prod = named_buf(root .. "/production.http", {
    "@BASE = https://prod.example.com",
    "",
    "### Products",
    "GET {{BASE}}/products?channel=",
    "X-Tenant: ",
    "",
  })

  it("never shares values between different hosts behind the same variable name", function()
    local items = complete(prod, 4)
    assert_nil(items["development-tenant"], "dev values must not reach production")
    assert_not_nil(items["production-tenant-shared"], "same resolved host shares values")
    items = complete(prod, 3)
    assert_nil(items["dev-channel"])
    assert_not_nil(items["prod-channel"])
  end)

  it("does not reuse values when the origin cannot be resolved", function()
    local unresolved = named_buf(root .. "/unresolved.http", {
      "### Products",
      "GET {{UNKNOWN_BASE}}/products?channel=",
      "X-Tenant: ",
      "",
    })
    local items = complete(unresolved, 2)
    assert_nil(items["development-tenant"])
    assert_nil(items["production-tenant-shared"])
    items = complete(unresolved, 1)
    assert_nil(items["dev-channel"])
    assert_nil(items["prod-channel"])
    vim.api.nvim_buf_delete(unresolved, { force = true })
  end)

  for _, b in ipairs({ dev, staging, prod }) do vim.api.nvim_buf_delete(b, { force = true }) end
  vim.fn.delete(root, "rf")
end)

describe("Editor intelligence: query names keep their URL encoding", function()
  local buf = new_buf({
    "### Search",
    "GET https://api.test/search?category%26type=book&Page=2&page=3",
    "",
    "### Edit",
    "GET https://api.test/search?",
    "",
  })

  it("inserts encoded names verbatim and shows the decoded form", function()
    set_line(buf, 4, "GET https://api.test/search?cat")
    local _, list = complete(buf, 4)
    local item
    for _, it_ in ipairs(list) do if it_.label == "category%26type" then item = it_ end end
    assert_not_nil(item, "label keeps the encoding")
    assert_equal(item.textEdit.newText, "category%26type=")
    assert_true(item.detail:find("decoded: category&type", 1, true) ~= nil)
    assert_equal(accept(buf, 4, nil, "category%26type"), "GET https://api.test/search?category%26type=")
  end)

  it("keeps case-distinct names and their values apart", function()
    set_line(buf, 4, "GET https://api.test/search?")
    local items = complete(buf, 4)
    assert_not_nil(items["Page"])
    assert_not_nil(items["page"])
    set_line(buf, 4, "GET https://api.test/search?Page=")
    items = complete(buf, 4)
    assert_not_nil(items["2"])
    assert_nil(items["3"], "values of `page` do not leak into `Page`")
  end)

  vim.api.nvim_buf_delete(buf, { force = true })
end)

describe("Editor intelligence: list-valued header members", function()
  local buf = new_buf({
    "### Request",
    "GET https://api.test/items",
    "Accept: application/json, text/html",
    "",
  })

  it("replaces only the active member of a list header", function()
    assert_equal(accept(buf, 2, #"Accept: application/json, text/ht", "text/plain"), "Accept: application/json, text/plain")
    set_line(buf, 2, "Accept: applica, text/html;q=0.8")
    assert_equal(accept(buf, 2, #"Accept: applica", "application/json"), "Accept: application/json, text/html;q=0.8")
  end)

  it("keeps member parameters such as q-values", function()
    set_line(buf, 2, "Accept-Language: en-US, pt;q=0.8")
    local items = complete(buf, 2, #"Accept-Language: en-US, pt")
    local item = items["pt-BR"]
    assert_not_nil(item, "individual members are offered when others exist")
    vim.lsp.util.apply_text_edits({ item.textEdit }, buf, "utf-8")
    assert_equal(vim.api.nvim_buf_get_lines(buf, 2, 3, false)[1], "Accept-Language: en-US, pt-BR;q=0.8")
  end)

  it("offers members not already listed instead of whole lists", function()
    set_line(buf, 2, "Accept-Encoding: gzip, ")
    local items = complete(buf, 2)
    assert_not_nil(items["br"])
    assert_nil(items["gzip"], "already present")
    assert_nil(items["gzip, deflate, br"], "whole lists would duplicate members")
    assert_equal(accept(buf, 2, nil, "br"), "Accept-Encoding: gzip, br")

    set_line(buf, 2, "Cache-Control: no-cache, max-age=0")
    assert_equal(accept(buf, 2, #"Cache-Control: no-c", "no-store"), "Cache-Control: no-store, max-age=0")
  end)

  it("still replaces whole single-value headers", function()
    set_line(buf, 2, "Content-Type: application/json, extra")
    assert_equal(accept(buf, 2, #"Content-Type: appl", "text/plain"), "Content-Type: text/plain")
  end)

  vim.api.nvim_buf_delete(buf, { force = true })
end)

describe("Editor intelligence: origin resolution matches request execution", function()
  local Request = require("nuntio.request")
  local root = vim.fn.tempname()
  vim.fn.mkdir(root .. "/.git", "p")
  local function named_buf(path, lines)
    local buf = new_buf(lines)
    vim.api.nvim_buf_set_name(buf, path)
    return buf
  end

  -- The trailing block-local `@BASE` makes the document-level value "dev",
  -- while the Shared block's "prod" wins for requests without their own.
  local main = named_buf(root .. "/main.http", {
    "### Shared",
    "@BASE = https://prod.example.com",
    "",
    "### Products",
    "GET {{BASE}}/products",
    "X-Tenant: ",
    "",
    "### Legacy",
    "@BASE = https://dev.example.com",
    "GET {{BASE}}/legacy",
    "",
  })
  local prod_values = named_buf(root .. "/prod.http", {
    "### Prod",
    "GET https://prod.example.com/x",
    "X-Tenant: prod-tenant",
    "",
  })
  local dev_values = named_buf(root .. "/dev.http", {
    "### Dev",
    "GET https://dev.example.com/x",
    "X-Tenant: dev-tenant",
    "",
  })

  it("applies Shared-block variables with runtime precedence", function()
    local lines = vim.api.nvim_buf_get_lines(main, 0, -1, false)
    local blocks, doc_vars = Document.parse_document(lines)
    local products
    for _, b in ipairs(blocks) do if b.name == "Products" then products = b end end
    local runtime = Request.resolve(products, doc_vars, root, main, Document.find_shared_block(blocks))
    assert_equal(UsageIndex.origin_of(runtime.url), "https://prod.example.com", "runtime uses the Shared value")
    assert_equal(UsageIndex.current_origin(main, lines, 5), "https://prod.example.com", "completion agrees with runtime")

    local items = complete(main, 5)
    assert_not_nil(items["prod-tenant"])
    assert_nil(items["dev-tenant"], "the document-level value must not decide the origin")
  end)

  for _, b in ipairs({ main, prod_values, dev_values }) do vim.api.nvim_buf_delete(b, { force = true }) end
  vim.fn.delete(root, "rf")
end)

describe("Editor intelligence: quoted strings in list headers", function()
  local buf = new_buf({
    "### Request",
    "GET https://api.test/items",
    'Prefer: example="a,b;c", return=repr',
    "",
  })

  it("does not split members on commas or semicolons inside quotes", function()
    assert_equal(accept(buf, 2, nil, "return=representation"), 'Prefer: example="a,b;c", return=representation')
    set_line(buf, 2, 'Prefer: retu, x="q,r"')
    assert_equal(accept(buf, 2, #"Prefer: retu", "return=minimal"), 'Prefer: return=minimal, x="q,r"')
  end)

  it("declines completion inside a quoted string", function()
    set_line(buf, 2, 'Prefer: example="a,b", return=minimal')
    local _, list = complete(buf, 2, #'Prefer: example="a,')
    assert_equal(#list, 0)
  end)

  vim.api.nvim_buf_delete(buf, { force = true })
end)
