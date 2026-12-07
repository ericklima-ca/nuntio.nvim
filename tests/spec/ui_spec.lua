local Highlights = require("nuntio.ui.highlights")
local History = require("nuntio.ui.history")
local Pickers = require("nuntio.ui.pickers")
local Store = require("nuntio.store")
local View = require("nuntio.ui.view")
local Winbar = require("nuntio.ui.winbar")

describe("Modern UI and Chain View", function()
  it("initializes highlights without error", function()
    Highlights.setup()
    local ns = Highlights.get_namespace()
    assert_true(ns ~= nil and ns > 0, "namespace created")
    assert_eq(Highlights.get_method_hl("GET"), "NuntioMethodGet")
    assert_eq(Highlights.get_method_hl("POST"), "NuntioMethodPost")
    assert_eq(Highlights.get_method_hl("DELETE"), "NuntioMethodDelete")
    assert_eq(Highlights.get_status_hl(200), "NuntioStatus2xx")
    assert_eq(Highlights.get_status_hl(404), "NuntioStatus4xx")
    assert_eq(Highlights.get_status_hl(500), "NuntioStatus5xx")
  end)

  it("renders modern winbar with tabs, metrics, and mouse handlers", function()
    local bar = Winbar.render("body", nil, 100)
    assert_true(bar:match("Body") ~= nil, "contains body label")
    assert_true(bar:match("NuntioWinbarActive") ~= nil, "has active tab highlight")
    assert_true(bar:match("NuntioWinbarClick_body") ~= nil, "has click callback")

    -- Test winbar with chain indicator and response metrics
    local fake_chain_resp = { status = 200, time = 100, chain = { step = 2, total = 2 } }
    local bar_chain = Winbar.render("chain", fake_chain_resp, 100)
    assert_true(bar_chain:match("Chain") ~= nil, "contains chain tab")
    assert_true(bar_chain:match("2%/2") ~= nil, "contains chain count")
    assert_true(bar_chain:match("200") ~= nil, "contains status 200")
  end)

  it("cycles through available tabs with next_view and prev_view", function()
    local fake_chain_resp = { status = 200, time = 100, chain = { step = 2, total = 2 } }
    Store.history = { fake_chain_resp }
    View.history_idx = 1
    View.active_view = "body"

    View.next_view()
    assert_eq(View.active_view, "headers")

    View.next_view()
    assert_eq(View.active_view, "headers_body")

    View.next_view()
    assert_eq(View.active_view, "chain")

    View.next_view()
    assert_eq(View.active_view, "stats")

    View.next_view()
    assert_eq(View.active_view, "verbose")

    View.next_view()
    assert_eq(View.active_view, "body")

    -- Test previous (left)
    View.prev_view()
    assert_eq(View.active_view, "verbose")

    View.prev_view()
    assert_eq(View.active_view, "stats")
  end)

  it("renders pure clean body at line 1 in body view", function()
    View.active_view = "body"
    View.display({
      id = "test_body",
      method = "GET",
      url = "https://api.com/users",
      status = 200,
      headers = { ["content-type"] = "application/json" },
      body = '{"name": "Alice", "role": "admin"}',
      raw_headers = "HTTP/1.1 200 OK\n\n",
    })

    local line1 = vim.api.nvim_buf_get_lines(View.bufnr, 0, 1, false)[1]
    assert_eq(line1, "{", "line 1 is the clean JSON body")
    View.close()
  end)

  it("formats and displays chain timeline with exported and injected variables", function()
    local fake_resp = {
      id = "test_1",
      name = "chained_request",
      method = "POST",
      url = "https://httpbin.org/anything",
      status = 200,
      status_text = "OK",
      time = 138.4,
      headers = {},
      raw_headers = "HTTP/1.1 200 OK\n\n",
      cookies = {},
      body = '{"success": true}',
      raw_body = '{"success": true}',
      json = { success = true },
      timestamp = os.time(),
      env = "dev",
      chain = {
        id = "ch_test_99",
        step = 2,
        total = 2,
        steps = {
          {
            step = 1,
            name = "create_session",
            method = "POST",
            url = "https://httpbin.org/post",
            status = 200,
            status_text = "OK",
            time = 142.1,
            size = 738,
            is_prereq = true,
            exported = {
              ["create_session.response.body.$.json.uuid"] = "cb9c1a5b-6910-4fb2-b457-a9c72a392d90",
            },
          },
          {
            step = 2,
            name = "chained_request",
            method = "POST",
            url = "https://httpbin.org/anything",
            status = 200,
            status_text = "OK",
            time = 138.4,
            size = 812,
            is_prereq = false,
            injected = {
              ["create_session.response.body.$.json.uuid"] = "cb9c1a5b-6910-4fb2-b457-a9c72a392d90",
            },
          },
        },
      },
    }

    Store.history = { fake_resp }
    View.history_idx = 1
    View.active_view = "chain"
    View.display(fake_resp)

    local lines = vim.api.nvim_buf_get_lines(View.bufnr, 0, -1, false)
    local full_text = table.concat(lines, "\n")

    -- Check chain timeline content
    assert_true(full_text:match("EXECUTION CHAIN TIMELINE") ~= nil, "chain title")
    assert_true(full_text:match("create_session") ~= nil, "step 1 name")
    assert_true(full_text:match("Upstream Prerequisite") ~= nil, "step 1 role")
    assert_true(full_text:match("cb9c1a5b") ~= nil, "exported variable value")
    assert_true(full_text:match("chained_request") ~= nil, "step 2 name")
    assert_true(full_text:match("Downstream Consumer") ~= nil, "step 2 role")
    assert_true(full_text:match("Active View") ~= nil, "active view marker")
    assert_true(full_text:match("piped into dependent request") ~= nil, "dependency edge")

    View.close()
  end)

  it("extracts variable references correctly from blocks", function()
    local RequestVars = require("nuntio.parser.request_vars")
    local block = {
      url = "https://api.com/users/{{auth.response.body.$.id}}",
      headers = { authorization = "Bearer {{auth.response.body.$.token}}" },
      body = '{"client": "{{login.response.body.$.client}}", "code": {{auth.response.headers.code}}}',
    }

    local refs = RequestVars.get_block_variable_references(block)
    assert_true(refs["auth"] ~= nil, "auth referenced")
    assert_true(refs["login"] ~= nil, "login referenced")
    assert_eq(#refs["auth"], 3)
    assert_eq(#refs["login"], 1)
  end)

  it("tracks chains formed via @env-json-key dynamic environment variables", function()
    local RequestVars = require("nuntio.parser.request_vars")
    local producer = {
      name = "auth_token_generator",
      url = "https://api.com/auth",
      metadata = {
        ["env-json-key"] = { "jwt_token = $.token" },
      },
    }
    local consumer = {
      name = "get_profile",
      url = "https://api.com/profile",
      headers = { authorization = "Bearer {{jwt_token}}" },
    }
    local all_blocks = { producer, consumer }

    local deps = RequestVars.get_block_dependencies(consumer, all_blocks)
    assert_eq(#deps, 1)
    assert_eq(deps[1], "auth_token_generator")

    local refs = RequestVars.get_block_variable_references(consumer, all_blocks)
    assert_true(refs["auth_token_generator"] ~= nil)
    assert_eq(refs["auth_token_generator"][1], "jwt_token")
  end)

  it("renders visible dividers on ### request boundaries", function()
    local Dividers = require("nuntio.ui.dividers")
    local Config = require("nuntio.config")
    Config.setup({
      dividers = { enabled = true, icon = "󰖟", hint = true, style = "above" },
    })

    local bufnr = vim.api.nvim_create_buf(true, false)
    vim.api.nvim_buf_set_lines(bufnr, 0, -1, false, {
      "@baseUrl = https://api.com",
      "",
      "### Shared",
      "User-Agent: my-agent",
      "",
      "### 1. First Request",
      "GET {{baseUrl}}/users",
      "",
      "### 2. Second Request",
      "POST {{baseUrl}}/users",
    })
    vim.bo[bufnr].filetype = "http"

    Dividers.render(bufnr)

    local ns_id = vim.api.nvim_create_namespace("nuntio_dividers")
    local marks = vim.api.nvim_buf_get_extmarks(bufnr, ns_id, 0, -1, { details = true })
    assert_eq(#marks, 3, "3 dividers rendered (including shared)")

    -- Mark 1 is ### Shared
    local m_shared = marks[1]
    assert_eq(m_shared[2], 2, "shared mark on row 2")
    assert_true(m_shared[4].virt_lines_above, "virt_lines_above is true")
    assert_true(m_shared[4].virt_lines[1][2][1]:match("SHARED DEFAULTS") ~= nil, "shared defaults header rule")
    assert_true(m_shared[4].virt_text[1][1]:match("Auto%-injected into all requests") ~= nil, "shared auto-injected badge")

    -- Mark 2 is runnable request
    local m_req = marks[2]
    assert_eq(m_req[2], 5, "request mark on row 5")
    assert_true(m_req[4].virt_text[2][1]:match("▶") ~= nil, "run symbol on runnable request")

    -- Test clear
    Dividers.clear(bufnr)
    local cleared = vim.api.nvim_buf_get_extmarks(bufnr, ns_id, 0, -1, {})
    assert_eq(#cleared, 0, "dividers cleared")
  end)

  it("applies header syntax highlights to headers inside ### Shared blocks", function()
    local Dividers = require("nuntio.ui.dividers")
    local bufnr = vim.api.nvim_create_buf(true, false)
    vim.api.nvim_buf_set_lines(bufnr, 0, -1, false, {
      "### Shared",
      "# Comment line",
      "User-Agent: nuntio.nvim/1.0",
      "X-Custom-Auth: Bearer {{token}}",
      "",
      "### 1. Test",
      "GET https://api.com",
    })
    vim.bo[bufnr].filetype = "http"

    Dividers.render(bufnr)

    local header_ns_id = vim.api.nvim_create_namespace("nuntio_shared_headers")
    local marks = vim.api.nvim_buf_get_extmarks(bufnr, header_ns_id, 0, -1, { details = true })
    assert_true(#marks >= 4, "extmarks applied to header keys and values in ### Shared")

    -- Check User-Agent header key mark
    local found_user_agent = false
    for _, mark in ipairs(marks) do
      if mark[2] == 2 and mark[4].hl_group == "NuntioHeaderKey" then
        found_user_agent = true
        assert_eq(mark[4].end_col, 10, "User-Agent is 10 chars")
        assert_eq(mark[4].priority, 130, "priority 130 overrides tree-sitter target_url")
      end
    end
    assert_true(found_user_agent, "User-Agent header key marked with NuntioHeaderKey")

    Dividers.clear(bufnr)
    local cleared = vim.api.nvim_buf_get_extmarks(bufnr, header_ns_id, 0, -1, {})
    assert_eq(#cleared, 0, "shared header marks cleared")
  end)

  it("decorates simplified multipart and RFC 7578 multipart bodies", function()
    local Dividers = require("nuntio.ui.dividers")
    local bufnr = vim.api.nvim_create_buf(true, false)
    vim.api.nvim_buf_set_lines(bufnr, 0, -1, false, {
      "### Simplified Multipart",
      "POST https://api.com/upload",
      "Content-Type: multipart/form-data",
      "",
      "title = My Document",
      "file = < ./data.json; type=application/json",
      "",
      "### Raw RFC 7578 Multipart",
      "POST https://api.com/upload",
      "Content-Type: multipart/form-data; boundary=----WebKitFormBoundary{{$timestamp}}",
      "",
      "------WebKitFormBoundary{{$timestamp}}",
      'Content-Disposition: form-data; name="title"',
      "",
      "Demo File Upload",
      "------WebKitFormBoundary{{$timestamp}}",
      'Content-Disposition: form-data; name="file"; filename="payload.json"',
      "Content-Type: application/json",
      "",
      "< ./payload.json",
      "------WebKitFormBoundary{{$timestamp}}--",
    })
    vim.bo[bufnr].filetype = "http"

    Dividers.render(bufnr)

    local header_ns_id = vim.api.nvim_create_namespace("nuntio_shared_headers")
    local marks = vim.api.nvim_buf_get_extmarks(bufnr, header_ns_id, 0, -1, { details = true })
    assert_true(#marks > 15, "extmarks applied to multipart bodies and boundaries")

    -- Verify simplified form field 'title ='
    local has_title_var = false
    for _, m in ipairs(marks) do
      if m[2] == 4 and m[4].hl_group == "NuntioDocVar" then
        has_title_var = true
      end
    end
    assert_true(has_title_var, "title field decorated with NuntioDocVar")

    -- Verify multipart boundary line has divider hl and variable hl
    local has_boundary = false
    local has_boundary_var = false
    for _, m in ipairs(marks) do
      if m[2] == 11 and m[4].hl_group == "NuntioBannerDoubleDivider" then
        has_boundary = true
      end
      if m[2] == 11 and m[4].hl_group == "NuntioVariable" then
        has_boundary_var = true
      end
    end
    assert_true(has_boundary, "MIME boundary decorated with NuntioBannerDoubleDivider")
    assert_true(has_boundary_var, "{{$timestamp}} in boundary decorated with NuntioVariable")

    -- Verify embedded Content-Disposition header
    local has_content_disp = false
    for _, m in ipairs(marks) do
      if m[2] == 12 and m[4].hl_group == "NuntioHeaderKey" then
        has_content_disp = true
      end
    end
    assert_true(has_content_disp, "Content-Disposition inside body decorated with NuntioHeaderKey")
  end)

  it("highlights HTTP requests, JSON bodies and nested template variables", function()
    vim.cmd("syntax on")
    local bufnr = vim.api.nvim_create_buf(true, false)
    vim.api.nvim_set_current_buf(bufnr)
    vim.bo[bufnr].filetype = "http"
    vim.api.nvim_buf_set_lines(bufnr, 0, -1, false, {
      "@baseUrl = https://api.com",
      "### Shared",
      "User-Agent: test-app",
      "# @name login_user",
      "### Login",
      "POST {{baseUrl}}/login",
      "Content-Type: application/json",
      "",
      "{",
      '  "user_id": "{{user_id}}",',
      '  "active": true',
      "}",
    })
    vim.cmd("syntax sync fromstart")

    -- Doc variable
    local syn_docvar = vim.fn.synIDattr(vim.fn.synID(1, 2, 1), "name")
    assert_eq(syn_docvar, "httpDocVarName")

    -- Shared delimiter keyword
    local syn_shared = vim.fn.synIDattr(vim.fn.synID(2, 6, 1), "name")
    assert_eq(syn_shared, "httpSharedKeyword")

    -- Metadata tag
    local syn_tag = vim.fn.synIDattr(vim.fn.synID(4, 4, 1), "name")
    assert_eq(syn_tag, "httpMetadataTag")

    -- Method
    local syn_post = vim.fn.synIDattr(vim.fn.synID(6, 2, 1), "name")
    assert_eq(syn_post, "httpMethodPost")

    -- JSON keyword inside request body
    local syn_json_key = vim.fn.synIDattr(vim.fn.synID(10, 5, 1), "name")
    assert_eq(syn_json_key, "jsonKeyword")

    -- Nested template variable inside JSON string
    local syn_var_in_json = vim.fn.synIDattr(vim.fn.synID(10, 16, 1), "name")
    assert_eq(syn_var_in_json, "httpVariable")
  end)

  it("evaluates live filter expressions (JSONPath and JQ)", function()
    local Filter = require("nuntio.ui.filter")
    local FilterExpression = require("nuntio.parser.filter_expression")
    local sample = '{"user": {"name": "Alice", "id": 42}, "roles": ["admin", "dev"]}'

    -- Empty query returns original
    local ok0, res0 = Filter.eval(sample, "")
    assert_true(ok0)
    assert_eq(res0, sample)

    -- JSONPath query
    local ok1, res1 = Filter.eval(sample, "$.user.name")
    assert_true(ok1)
    assert_eq(res1, "Alice")

    -- Dot notation fallback
    local ok2, res2 = Filter.eval(sample, ".user.id")
    assert_true(ok2)
    assert_true(res2:find("42") ~= nil)

    -- Array index
    local ok3, res3 = Filter.eval(sample, "$.roles[0]")
    assert_true(ok3)
    assert_eq(res3, "admin")

    -- Invalid / non-existent path
    local ok4, res4 = Filter.eval(sample, "$.user.nonexistent")
    assert_true(ok4)
    assert_eq(res4, "[]")
    local _, _, empty_status = Filter.eval(sample, "$.user.nonexistent")
    assert_eq(empty_status, "no_matches")

    assert_eq(FilterExpression.classify("$.user.name"), "jsonpath")
    assert_eq(FilterExpression.classify(".user.name"), "jsonpath")
    assert_eq(FilterExpression.classify("$['contains|literal']"), "jsonpath")
    assert_eq(FilterExpression.classify("length"), "jq")
    assert_eq(FilterExpression.classify("keys"), "jq")
    assert_eq(FilterExpression.classify("type"), "jq")
    if vim.fn.executable("jq") == 1 then
      for _, expression in ipairs({ "length", "keys", "type" }) do
        local jq_ok, jq_result = Filter.eval(sample, expression)
        assert_true(jq_ok, expression)
        assert_true(jq_result ~= "")
      end
      local jq_empty_ok, jq_empty, jq_empty_status = Filter.eval(sample, "select(.missing)")
      assert_true(jq_empty_ok)
      assert_eq(jq_empty, "[]")
      assert_eq(jq_empty_status, "no_matches")
    end
  end)

  it("evaluates native wildcard completion without jq, including nested and quoted paths", function()
    local Filter = require("nuntio.ui.filter")
    local Expression = require("nuntio.parser.filter_expression")
    local Completion = require("nuntio.parser.json_completion")
    local body = '{"items":[{"id":1},{"id":2}],"orders":[{"items":[{"id":3}]}],"a*|+":7}'
    assert_eq(Expression.classify("$.items[*].id"), "jsonpath")
    assert_eq(Expression.classify("$['a*|+']"), "jsonpath")
    local query = "$.items["
    local result = Completion.complete({ tree = Completion.get_tree(body, "wildcard-regression"), expression = query, cursor_col = #query })
    local wildcard
    for _, candidate in ipairs(result.candidates) do if candidate.label == "[*]" then wildcard = candidate end end
    assert_not_nil(wildcard)
    local completed = query:sub(1, result.replace_start) .. wildcard.insert_text .. ".id"
    local old_path = vim.env.PATH
    vim.env.PATH = ""
    local ok, value = Filter.eval(body, completed)
    local nested_ok, nested = Filter.eval(body, "$.orders[*].items[*].id")
    local quoted_ok, quoted = Filter.eval(body, "$['a*|+']")
    vim.env.PATH = old_path
    assert_true(ok)
    assert_eq(vim.inspect(vim.json.decode(value)), vim.inspect({ 1, 2 }))
    assert_true(nested_ok)
    assert_eq(vim.inspect(vim.json.decode(nested)), vim.inspect({ 3 }))
    assert_true(quoted_ok)
    assert_eq(quoted, "7")
    Completion.invalidate("wildcard-regression")
  end)

  it("falls back to jq for general valid expressions in committed and live evaluation", function()
    if vim.fn.executable("jq") ~= 1 then return end
    local Filter = require("nuntio.ui.filter")
    local Expression = require("nuntio.parser.filter_expression")
    local sample = '{"items":[1,2,3,4],"user":{"name":"A"}}'
    for _, expression in ipairs({ "add", "flatten", "to_entries", ".items[-1]", ".items[1:3]", ".user?" }) do
      local body = (expression == "add" or expression == "flatten") and "[[1],[2,3]]" or sample
      local expected = vim.fn.system({ "jq", expression }, body)
      assert_eq(vim.v.shell_error, 0, expression)
      assert_eq(Expression.classify(expression), "jq", expression)
      local ok, result = Filter.eval(body, expression)
      assert_true(ok, expression)
      assert_eq(result, expected, expression)
    end
    assert_eq(Expression.classify("$.items[1:3]"), "invalid")
    local old_path = vim.env.PATH
    vim.env.PATH = ""
    local unavailable, _, status = Filter.eval(sample, ".items[-1]")
    vim.env.PATH = old_path
    assert_true(not unavailable)
    assert_eq(status, "unavailable")

    local Session = require("nuntio.ui.session")
    local response = { id = "jq-fallback-preview", method = "GET", url = "/", status = 200,
      headers = { ["content-type"] = "application/json" }, body = sample, raw_headers = "" }
    Store.add_response(response)
    View.display(response)
    Filter.open()
    vim.api.nvim_buf_set_lines(Filter.filter_bufnr, 0, -1, false, { ".items[-1]" })
    vim.api.nvim_exec_autocmds("TextChanged", { buffer = Filter.filter_bufnr })
    local ok = vim.wait(2000, function()
      return Filter.live_timer == nil and Filter.live_job == nil
    end, 10)
    local preview = table.concat(vim.api.nvim_buf_get_lines(Session.state.bufnr, 0, -1, false), "\n")
    vim.api.nvim_buf_delete(Filter.filter_bufnr, { force = true })
    View.close()
    Store.clear_history()
    assert_true(ok)
    assert_eq(vim.trim(preview), "4")
  end)

  it("retains the last preview while a jq constructor is incomplete", function()
    if vim.fn.executable("jq") ~= 1 then
      print("  SKIP jq preview: jq not installed")
      return
    end
    local Filter = require("nuntio.ui.filter")
    local Session = require("nuntio.ui.session")
    local response = { id = "jq-incomplete-preview", method = "GET", url = "/", status = 200,
      headers = { ["content-type"] = "application/json" }, body = '{"itens":[{"id":1}]}', raw_headers = "" }
    Store.add_response(response)
    View.display(response)
    Filter.open()
    vim.api.nvim_buf_set_lines(Filter.filter_bufnr, 0, -1, false, { ".itens | length" })
    vim.api.nvim_exec_autocmds("TextChanged", { buffer = Filter.filter_bufnr })
    assert_true(vim.wait(2000, function() return Filter.live_timer == nil and Filter.live_job == nil end, 10))
    local preview = vim.api.nvim_buf_get_lines(Session.state.bufnr, 0, -1, false)
    vim.api.nvim_buf_set_lines(Filter.filter_bufnr, 0, -1, false, { ".itens | map({" })
    vim.api.nvim_exec_autocmds("TextChanged", { buffer = Filter.filter_bufnr })
    assert_true(vim.wait(2000, function() return Filter.live_timer == nil end, 10))
    assert_eq(vim.inspect(vim.api.nvim_buf_get_lines(Session.state.bufnr, 0, -1, false)), vim.inspect(preview))
    assert_nil(Filter.live_job)
    local marks = vim.api.nvim_buf_get_extmarks(Filter.filter_bufnr, vim.api.nvim_create_namespace("nuntio_filter_prompt"), 0, -1, { details = true })
    assert_true(vim.inspect(marks):find("Incomplete expression", 1, true) ~= nil)
    vim.api.nvim_buf_delete(Filter.filter_bufnr, { force = true })
    View.close()
    Store.clear_history()
  end)

  it("uses native completion through a constructor and preserves closing delimiters", function()
    local socket = vim.fn.tempname()
    local root = vim.fn.getcwd()
    local init = string.format([[
      vim.opt.rtp:prepend(%q)
      local Store = require("nuntio.store")
      local View = require("nuntio.ui.view")
      local response = { id = "completion-ui", method = "GET", url = "/", status = 200,
        headers = { ["content-type"] = "application/json" },
        body = '{"itens":[{"nome_produto":"A","id_material":"1","url_site":"url"}]}', raw_headers = "" }
      Store.add_response(response)
      View.display(response)
      require("nuntio.ui.filter").open()
    ]], root)
    local child = vim.system({
      vim.v.progpath, "--headless", "--clean", "-u", "NONE", "--listen", socket,
      "-c", "lua " .. init,
    }, { text = true })
    local function remote(flag, arg)
      local result = vim.system({ vim.v.progpath, "--server", socket, flag, arg }, { text = true }):wait(3000)
      assert_eq(result.code, 0, result.stderr)
      return result.stdout
    end
    local function snapshot()
      return vim.json.decode(remote("--remote-expr", 'json_encode([getline(1),pumvisible(),complete_info().selected,&completeopt,mode()])'))
    end
    local function await_menu()
      assert_true(vim.wait(2500, function() return snapshot()[2] == 1 end, 50), "completion menu did not open")
    end
    local ok, err = pcall(function()
      assert_true(vim.wait(3000, function() return vim.uv.fs_stat(socket) ~= nil end, 20), "child server did not start")
      remote("--remote-send", ".itens | map({")
      await_menu()
      local initial = snapshot()
      assert_eq(initial[1], ".itens | map({")
      assert_eq(initial[3], -1)
      remote("--remote-send", "<C-n><C-n><Tab>,")
      await_menu()
      assert_eq(snapshot()[1], ".itens | map({nome_produto,")
      remote("--remote-send", "<Tab>,")
      await_menu()
      assert_eq(snapshot()[1], ".itens | map({nome_produto,id_material,")
      remote("--remote-send", "<Tab>})")
      assert_true(vim.wait(1000, function() return snapshot()[1] == ".itens | map({nome_produto,id_material,url_site})" end, 50))
      assert_eq(snapshot()[4], initial[4], "completeopt is restored")
      remote("--remote-expr", 'execute("call setline(1, \\".itens | map({nome_pr})\\") | call cursor(1, 22)")')
      remote("--remote-send", "<C-Space>")
      await_menu()
      remote("--remote-send", "<Tab>")
      assert_true(vim.wait(1000, function() return snapshot()[1] == ".itens | map({nome_produto})" end, 50))
      remote("--remote-send", "<C-Space>")
      await_menu()
      remote("--remote-send", "<Esc>")
      assert_true(vim.wait(1000, function() return snapshot()[2] == 0 end, 50))
      assert_eq(snapshot()[5], "i", "escape dismisses completion without closing the prompt")
    end)
    child:kill(15)
    child:wait(3000)
    if not ok then error(err) end
  end)

  it("previews root JSON values consistently with committed evaluation", function()
    local Filter = require("nuntio.ui.filter")
    local Session = require("nuntio.ui.session")
    local results = {}
    for index, body in ipairs({ '"hello"', '12', 'true', 'false', 'null', '{"a":1}', '[1,2]' }) do
      local response = { id = "root-preview-" .. index, method = "GET", url = "/", status = 200,
        headers = { ["content-type"] = "application/json" }, body = body, raw_headers = "" }
      Store.add_response(response)
      View.display(response)
      Filter.open()
      vim.api.nvim_buf_set_lines(Filter.filter_bufnr, 0, -1, false, { "$" })
      vim.api.nvim_exec_autocmds("TextChanged", { buffer = Filter.filter_bufnr })
      vim.wait(350, function()
        return Filter.live_timer == nil
      end, 10)
      local preview = table.concat(vim.api.nvim_buf_get_lines(Session.state.bufnr, 0, -1, false), "\n")
      local ok, committed = Filter.eval(body, "$")
      results[#results + 1] = { body = body, ok = ok, preview = preview, committed = committed }
      vim.api.nvim_buf_delete(Filter.filter_bufnr, { force = true })
      View.close()
      Store.clear_history()
    end
    for _, result in ipairs(results) do
      assert_true(result.ok, result.body)
      assert_eq(result.preview, result.committed, result.body)
    end
  end)

  it("keeps successful empty filters empty in rendering, copy, and response navigation", function()
    local View = require("nuntio.ui.view")
    local Store = require("nuntio.store")
    local Session = require("nuntio.ui.session")
    local first = {
      id = "empty_filter_first",
      method = "GET",
      url = "https://api.com/first",
      status = 200,
      headers = { ["content-type"] = "application/json" },
      body = '{"items":[{"id":1}]}',
      raw_headers = "",
    }
    local second = {
      id = "empty_filter_second",
      method = "GET",
      url = "https://api.com/second",
      status = 200,
      headers = { ["content-type"] = "application/json" },
      body = '{"items":[{"id":2}]}',
      raw_headers = "",
    }
    Store.add_response(first)
    Store.add_response(second)
    Session.set_filter("$.items[9]", first)
    View.display(first)
    assert_eq(vim.api.nvim_buf_get_lines(View.bufnr, 0, 1, false)[1], "[]")
    View.copy_body()
    assert_eq(vim.fn.getreg('"'), "[]")

    View.nav_history(1)
    assert_eq(Session.get_selected(), second)
    View.nav_history(-1)
    assert_eq(Session.get_selected(), first)
    assert_eq(vim.api.nvim_buf_get_lines(View.bufnr, 0, 1, false)[1], "[]")

    Session.clear_filter(first)
    View.close()
    Store.clear_history()
  end)

  it("integrates live filter with response view and winbar", function()
    local View = require("nuntio.ui.view")
    local Filter = require("nuntio.ui.filter")
    local Winbar = require("nuntio.ui.winbar")
    local Store = require("nuntio.store")

    local fake_resp = {
      id = "test_filter_resp",
      method = "GET",
      url = "https://api.com/profile",
      status = 200,
      headers = { ["content-type"] = "application/json" },
      body = '{"profile": {"username": "nuntio_user", "role": "lead"}}',
      raw_headers = "HTTP/1.1 200 OK\n\n",
    }
    Store.add_response(fake_resp)

    View.active_view = "body"
    View.display(fake_resp)

    -- Initially un-filtered
    local l1 = vim.api.nvim_buf_get_lines(View.bufnr, 0, 1, false)[1]
    assert_eq(l1, "{", "clean JSON body without filter")

    -- Apply filter
    Filter.active_filter = "$.profile.username"
    View.switch_view("body")

    local l_filtered = vim.api.nvim_buf_get_lines(View.bufnr, 0, 1, false)[1]
    assert_eq(l_filtered, "nuntio_user", "body view displays filtered value")

    -- Verify winbar shows active filter indicator without shortcut clutter
    local wb_str = Winbar.render("body", fake_resp, 100)
    assert_true(wb_str:find("filter: %$%.profile%.username") ~= nil, "winbar contains filter indicator")
    assert_true(wb_str:find("F:Filter") == nil, "winbar does not contain legacy shortcut clutter")

    -- Clear filter
    Filter.clear()
    assert_nil(Filter.active_filter)

    local l_cleared = vim.api.nvim_buf_get_lines(View.bufnr, 0, 1, false)[1]
    assert_true(l_cleared == "{" or l_cleared:find("profile") ~= nil, "restores full body")

    View.close()
  end)

  it("skips completion parsing for oversized responses and explains the limit", function()
    local View = require("nuntio.ui.view")
    local Filter = require("nuntio.ui.filter")
    local Store = require("nuntio.store")
    local response = {
      id = "oversized_filter_completion",
      method = "GET",
      url = "https://api.com/large",
      status = 200,
      headers = { ["content-type"] = "application/json" },
      body = string.rep(" ", 262145),
      raw_headers = "HTTP/1.1 200 OK\n\n",
    }
    Store.add_response(response)
    View.active_view = "body"
    View.display(response)
    Filter.open()
    assert_nil(Filter.completion_tree, "large response is not parsed for completions")

    local maps = vim.api.nvim_buf_get_keymap(Filter.filter_bufnr, "i")
    for _, map in ipairs(maps) do
      if map.lhs == "<C-Space>" then map.callback(); break end
    end
    local ns = vim.api.nvim_create_namespace("nuntio_filter_prompt")
    local marks = vim.api.nvim_buf_get_extmarks(Filter.filter_bufnr, ns, 0, -1, { details = true })
    local message = ""
    for _, mark in ipairs(marks) do
      for _, chunk in ipairs((mark[4] or {}).virt_text or {}) do
        message = message .. chunk[1]
      end
    end
    assert_true(message:find("response exceeds size limit", 1, true) ~= nil, message)

    local normal_maps = vim.api.nvim_buf_get_keymap(Filter.filter_bufnr, "n")
    for _, map in ipairs(normal_maps) do
      if map.lhs == "<Esc>" then map.callback(); break end
    end
    View.close()
  end)

  it("collects requests with rich metadata across buffer and workspace", function()
    local sample_doc = {
      "@baseUrl = https://api.test.com",
      "",
      "### Shared",
      "User-Agent: test-suite",
      "",
      "### 1. List Users",
      "# @name list_users",
      "GET {{baseUrl}}/users",
      "Accept: application/json",
      "",
      "### 2. Create User",
      "# @name create_user",
      "POST {{baseUrl}}/users",
      "Content-Type: application/json",
      "",
      '{"name": "tester"}',
    }

    local bufnr = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_buf_set_lines(bufnr, 0, -1, false, sample_doc)
    vim.bo[bufnr].filetype = "http"

    -- 1. Buffer scope
    local buf_items = Pickers.collect_requests("buffer", bufnr)
    assert_eq(#buf_items, 2, "found 2 runnable requests in buffer")
    assert_eq(buf_items[1].method, "GET")
    assert_eq(buf_items[1].name, "list_users")
    assert_true(buf_items[1].url:find("/users") ~= nil)
    assert_true(#buf_items[1].preview_lines > 0)
    assert_eq(buf_items[2].method, "POST")
    assert_eq(buf_items[2].name, "create_user")
    assert_true(buf_items[2].shared_block ~= nil, "attached shared block")

    -- 2. Workspace scope
    local ws_items = Pickers.collect_requests("workspace")
    assert_true(#ws_items >= 19, "workspace scan found demo.http requests")
    local found_post = false
    for _, it in ipairs(ws_items) do
      if it.method == "POST" and it.name == "create_session" then
        found_post = true
        assert_true(it.filepath:find("demo.http") ~= nil)
        break
      end
    end
    assert_true(found_post, "found create_session from demo.http")

    -- 3. Jump to item
    local win = vim.api.nvim_get_current_win()
    vim.api.nvim_win_set_buf(win, bufnr)
    Pickers.jump_to(buf_items[2])
    local cur_pos = vim.api.nvim_win_get_cursor(win)
    assert_eq(cur_pos[1], buf_items[2].start_line, "jumped cursor to request start line")

    -- 4. Run item directly from picker
    local Runner = require("nuntio.runner")
    local original_run = Runner.run_block
    local ran_block = nil
    Runner.run_block = function(block)
      ran_block = block
    end

    Pickers.run_item(buf_items[1])
    assert_true(ran_block ~= nil, "invoked Runner.run_block")
    assert_eq(ran_block.method, "GET")
    Runner.run_block = original_run

    vim.api.nvim_buf_delete(bufnr, { force = true })
  end)

  it("opens dual-pane builtin picker with live preview and handles search", function()
    local sample_doc = {
      "### @name test_endpoint",
      "GET https://httpbin.org/get",
      "Accept: application/json",
    }
    local bufnr = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_buf_set_lines(bufnr, 0, -1, false, sample_doc)
    vim.bo[bufnr].filetype = "http"

    local items = Pickers.collect_requests("buffer", bufnr)
    assert_eq(#items, 1)

    -- Test pick_builtin
    Pickers.pick_builtin(items, { bufnr = bufnr, scope = "buffer" })

    -- Find created floating windows
    local wins = vim.api.nvim_list_wins()
    local float_wins = {}
    for _, w in ipairs(wins) do
      local cfg = vim.api.nvim_win_get_config(w)
      if cfg.relative ~= "" then
        table.insert(float_wins, w)
      end
    end

    assert_true(#float_wins >= 3, "opened prompt, list, and preview floating windows")

    -- Clean up all floating windows
    for _, w in ipairs(float_wins) do
      if vim.api.nvim_win_is_valid(w) then
        pcall(vim.api.nvim_win_close, w, true)
      end
    end
    vim.api.nvim_buf_delete(bufnr, { force = true })
  end)
end)
