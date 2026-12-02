local Config = require("nuntio.config")
local Document = require("nuntio.parser.document")
local JsonCursor = require("nuntio.parser.json_cursor")
local JsonExplorer = require("nuntio.ui.json_explorer")
local RequestId = require("nuntio.request_id")
local Session = require("nuntio.ui.session")
local SourceEdit = require("nuntio.source_edit")
local Store = require("nuntio.store")
local Utils = require("nuntio.utils")
local View = require("nuntio.ui.view")

local function reset_state()
  JsonExplorer.close_menu()
  JsonExplorer.close_tree()
  JsonExplorer.clear_cache()
  View.close()
  if Session.state.bufnr and vim.api.nvim_buf_is_valid(Session.state.bufnr) then
    pcall(vim.api.nvim_buf_delete, Session.state.bufnr, { force = true })
  end
  Store.clear_history()
  Session.reset()
  Config.setup({})
end

describe("JSON Explorer: Cursor JSONPath Engine & Lossless AST", function()
  it("parses formatted JSON with exact spans, key order, 64-bit ints, special keys, and sibling paths", function()
    local json_str = Utils.format_json('{"z_id":9007199254740993,"content-type":"application/json","items":[{"sku":"A1","price":129.90,"active":true,"note":null}]}')
    local tree = JsonCursor.parse_tree(json_str)
    assert_not_nil(tree, "parsed root tree")
    assert_eq(tree.kind, "object")
    assert_eq(tree.path, "$")
    assert_eq(#tree.children, 3)

    -- Preserves exact key order & 64-bit raw integer
    assert_eq(tree.children[1].key, "z_id")
    assert_eq(tree.children[1].raw, "9007199254740993")
    assert_eq(tree.children[1].path, "$.z_id")

    -- Escapes special keys with bracket notation
    assert_eq(tree.children[2].key, "content-type")
    assert_eq(tree.children[2].path, "$['content-type']")

    -- Nested array element properties compute exact path + wildcard/jq sibling paths
    local items_node = tree.children[3]
    assert_eq(items_node.kind, "array")
    assert_eq(items_node.path, "$.items")
    local price_node = items_node.children[1].children[2]
    assert_eq(price_node.key, "price")
    assert_eq(price_node.raw, "129.90")
    assert_eq(price_node.path, "$.items[0].price")
    assert_eq(price_node.jq_path, ".items[0].price")
    assert_eq(price_node.sibling_path, "$.items[*].price")
    assert_eq(price_node.sibling_jq, ".items[].price")

    -- Locates node whether cursor is on value, key, or leading line indentation
    local found_on_indent = JsonCursor.node_at_pos(tree, price_node.entry_start_line, 0)
    assert_not_nil(found_on_indent)
    assert_eq(found_on_indent.path, "$.items[0].price", "indentation resolves ergonomically to field on that line")

    local found_on_val = JsonCursor.node_at_pos(tree, price_node.start_line, price_node.start_col)
    assert_not_nil(found_on_val)
    assert_eq(found_on_val.path, "$.items[0].price")

    -- Suggests clean snake_case var names and assertion options
    assert_eq(JsonCursor.suggest_var_name(price_node), "price")
    assert_eq(JsonCursor.suggest_var_name({ key = "accessToken" }), "access_token")
    local a_opts = JsonCursor.assertion_options(price_node)
    assert_true(#a_opts >= 2, "offers exists and value assertions for number field")
    assert_nil(JsonCursor.parse_tree('{"broken": '), "invalid JSON safely returns nil")
  end)

  it("resolves JSONPath under cursor in both Body and All views and updates statusline breadcrumb", function()
    reset_state()

    local body = '{"items":[{"id":42,"price":129.90,"name":"Coffee"}]}'
    local resp = {
      id = "je_1",
      name = "List products",
      method = "GET",
      url = "https://api.example.com/api/products",
      status = 200,
      status_text = "OK",
      http_version = "HTTP/2",
      time = 110,
      headers = { ["content-type"] = "application/json" },
      raw_headers = "HTTP/2 200\nContent-Type: application/json\nCache-Control: private\n\n",
      body = body,
      raw_body = body,
    }
    Store.add_response(resp)

    -- 1. Body view cursor resolution
    View.active_view = "body"
    View.display(resp, { focus = true })
    local lines = vim.api.nvim_buf_get_lines(View.bufnr, 0, -1, false)
    local price_lnum = nil
    for i, l in ipairs(lines) do
      if l:find('"price"', 1, true) then
        price_lnum = i
        break
      end
    end
    assert_not_nil(price_lnum, "located price line in Body view")
    vim.api.nvim_win_set_cursor(View.winid, { price_lnum, 4 })
    local node_body = JsonExplorer.get_node_at_cursor()
    assert_not_nil(node_body, "resolved node in Body view")
    assert_eq(node_body.path, "$.items[0].price")
    assert_eq(JsonExplorer.get_cursor_breadcrumb(), "$.items[0].price")

    -- Statusline shows live breadcrumb on CursorMoved
    vim.api.nvim_exec_autocmds("CursorMoved", { buffer = View.bufnr })
    local stl = vim.api.nvim_get_option_value("statusline", { scope = "local", win = View.winid })
    assert_true(stl:find("$.items[0].price", 1, true) ~= nil, "statusline shows live JSONPath breadcrumb")

    -- 2. All view cursor resolution (accounting for RESPONSE HEADERS offset!)
    View.switch_view("headers_body")
    local all_lines = vim.api.nvim_buf_get_lines(View.bufnr, 0, -1, false)
    local all_price_lnum = nil
    for i, l in ipairs(all_lines) do
      if l:find('"price"', 1, true) then
        all_price_lnum = i
        break
      end
    end
    assert_not_nil(all_price_lnum, "located price line in All view")
    assert_true(all_price_lnum > price_lnum, "All view body starts below headers")

    -- Cursor on header line returns nil (no false JSONPath)
    vim.api.nvim_win_set_cursor(View.winid, { 2, 0 })
    assert_nil(JsonExplorer.get_node_at_cursor(), "headers region in All view returns nil node")

    -- Cursor on JSON field line in All view resolves exact path
    vim.api.nvim_win_set_cursor(View.winid, { all_price_lnum, 0 })
    local node_all = JsonExplorer.get_node_at_cursor()
    assert_not_nil(node_all, "resolved node in All view")
    assert_eq(node_all.path, "$.items[0].price")

    -- Copy JSONPath at cursor copies exact path to register
    JsonExplorer.copy_path_at_cursor()
    assert_eq(vim.fn.getreg('"'), "$.items[0].price")

    reset_state()
  end)

  it("supports contextual actions, chain ref auto-naming, and collapsible tree explorer cleanly", function()
    reset_state()

    -- Create originating HTTP buffer with an unnamed request
    local http_buf = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_set_option_value("filetype", "http", { buf = http_buf })
    local doc_lines = {
      "### Fetch catalog",
      "GET https://api.example.com/api/products",
    }
    vim.api.nvim_buf_set_lines(http_buf, 0, -1, false, doc_lines)
    local blocks = Document.parse_document(doc_lines)
    local ref = RequestId.from_block(blocks[1], http_buf, blocks)

    local body = '{"items":[{"id":7,"price":99.50}]}'
    local resp = {
      id = "je_2",
      name = "Fetch catalog",
      method = "GET",
      url = "https://api.example.com/api/products",
      status = 200,
      status_text = "OK",
      headers = { ["content-type"] = "application/json" },
      raw_headers = "HTTP/2 200\nContent-Type: application/json\n\n",
      body = body,
      raw_body = body,
      request_ref = ref,
    }
    Store.add_response(resp)
    View.active_view = "body"
    View.display(resp, { focus = true })

    -- Copy chain reference automatically inserts `# @name` into the originating request!
    local tree = JsonCursor.parse_tree(Utils.format_json(body))
    local id_node = tree.children[1].children[1].children[1]
    JsonExplorer.action_copy_chain_ref(id_node, resp)
    local copied = vim.fn.getreg('"')
    assert_true(copied:find("fetch_catalog.response.body.$.items[0].id", 1, true) ~= nil, "copied chain ref: " .. copied)
    local updated_doc = table.concat(vim.api.nvim_buf_get_lines(http_buf, 0, -1, false), "\n")
    assert_true(updated_doc:find("# @name fetch_catalog", 1, true) ~= nil, "auto-inserted # @name into source buffer")

    -- SourceEdit deduplicates directives cleanly
    local res1 = SourceEdit.insert_directives(resp, { "# @assert status == 200", "# @assert body $.items[0].id exists" })
    assert_true(res1.ok and res1.inserted == 2 and res1.skipped == 0)
    local res2 = SourceEdit.insert_directives(resp, { "# @assert status == 200", "# @assert body $.items[0].price > 0" })
    assert_true(res2.ok and res2.inserted == 1 and res2.skipped == 1, "deduplicates existing directive")

    -- Open contextual menu and collapsible tree explorer without errors
    local lines = vim.api.nvim_buf_get_lines(View.bufnr, 0, -1, false)
    for i, l in ipairs(lines) do
      if l:find('"id"', 1, true) then
        vim.api.nvim_win_set_cursor(View.winid, { i, 4 })
        break
      end
    end
    JsonExplorer.open_actions()
    assert_true(JsonExplorer.menu_winid ~= nil and vim.api.nvim_win_is_valid(JsonExplorer.menu_winid), "action menu opened")
    JsonExplorer.close_menu()

    JsonExplorer.open_tree("$.items[0].id")
    assert_true(JsonExplorer.tree_winid ~= nil and vim.api.nvim_win_is_valid(JsonExplorer.tree_winid), "tree explorer opened")
    local tree_buf = vim.api.nvim_win_get_buf(JsonExplorer.tree_winid)
    assert_true(not Utils.is_http_document(tree_buf), "tree explorer buffer is isolated from HTTP docs")
    JsonExplorer.close_tree()

    pcall(vim.api.nvim_buf_delete, http_buf, { force = true })
    reset_state()
  end)
end)
