local Assertions = require("nuntio.assertions")
local Document = require("nuntio.parser.document")
local RequestId = require("nuntio.request_id")
local Session = require("nuntio.ui.session")
local SourceEdit = require("nuntio.source_edit")
local Store = require("nuntio.store")
local TestGen = require("nuntio.test_gen")
local TestGenView = require("nuntio.ui.test_gen_view")
local Utils = require("nuntio.utils")

describe("Assertion Generator: Smart # @assert Generation & Selector UI", function()
  it("distinguishes stable fields from volatile/sensitive values and keeps duration opt-in", function()
    -- Put volatile timestamps/tokens BEFORE stable fields to prove stable fields are prioritized!
    local body = [[{
      "request_id": "550e8400-e29b-41d4-a716-446655440000",
      "created_at": "2026-12-02T17:00:00Z",
      "access_token": "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjMifQ.sig1234567890",
      "api_secret": "super-secret-value-never-embed",
      "ok": true,
      "items": [
        {
          "updated_at": "2026-12-02T16:59:00Z",
          "id_material": "SKU-9001",
          "name": "Espresso",
          "price": 42.5
        }
      ]
    }]]

    local resp = {
      id = "tg_1",
      name = "Search products",
      method = "GET",
      url = "https://api.example.com/api/products",
      status = 200,
      status_text = "OK",
      time = 420,
      headers = { ["content-type"] = "application/json; charset=utf-8" },
      raw_headers = "HTTP/2 200\nContent-Type: application/json; charset=utf-8\n\n",
      body = body,
      raw_body = body,
      json = vim.json.decode(body),
    }

    local suggestions = TestGen.generate(resp)
    assert_true(#suggestions >= 5, "generated multiple suggestions")

    local found_status, found_ct, found_item_id, found_ok_val, found_duration = false, false, false, false, false
    for _, s in ipairs(suggestions) do
      -- Every single suggestion MUST parse cleanly with Assertions.parse
      local parsed, err = Assertions.parse(s.expr)
      assert_not_nil(parsed, "valid assertion syntax for `" .. s.expr .. "`: " .. tostring(err))

      -- NEVER embed secret/token/JWT/UUID/timestamp literal values!
      assert_true(not s.expr:find("super-secret-value-never-embed", 1, true), "never leaks secret value")
      assert_true(not s.expr:find("eyJhbGci", 1, true), "never leaks JWT value")
      assert_true(not s.expr:find("550e8400-e29b", 1, true), "never embeds UUID literal in equality check")
      assert_true(not s.expr:find("2026-12-02T17:00:00Z", 1, true), "never embeds ISO timestamp literal")

      -- Every default-selected assertion must PASS against the response it was generated from!
      if s.selected then
        local ok_eval, actual, msg = Assertions.evaluate(parsed, resp)
        assert_true(ok_eval, string.format("default assertion `%s` passes (actual=%s, msg=%s)", s.expr, tostring(actual), tostring(msg)))
      end

      if s.expr == "status == 200" then
        found_status = true
        assert_true(s.selected, "status == 200 selected by default")
      elseif s.expr == "header Content-Type contains application/json" then
        found_ct = true
        assert_true(s.selected, "base Content-Type selected without charset noise")
      elseif s.expr == "body $.items[0].id_material exists" then
        found_item_id = true
        assert_true(s.selected, "representative array item field exists selected by default")
      elseif s.expr == "body $.ok == true" then
        found_ok_val = true
        assert_true(s.selected, "stable boolean flag selected by default")
      elseif s.category == "performance" then
        found_duration = true
        assert_true(not s.selected, "duration threshold is explicitly opt-in (unchecked by default)")
        assert_true(s.expr:match("^duration < %d+$") ~= nil, "rounded duration threshold: " .. s.expr)
      end
    end

    assert_true(found_status, "suggested status == 200")
    assert_true(found_ct, "suggested Content-Type assertion")
    assert_true(found_item_id, "suggested $.items[0].id_material exists")
    assert_true(found_ok_val, "suggested stable boolean flag assertion")
    assert_true(found_duration, "suggested opt-in performance threshold")
  end)

  it("deduplicates existing assertions and opens/closes the interactive selector cleanly", function()
    local http_buf = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_set_option_value("filetype", "http", { buf = http_buf })
    local doc_lines = {
      "### Search products",
      "# @assert status == 200",
      "GET https://api.example.com/api/products",
    }
    vim.api.nvim_buf_set_lines(http_buf, 0, -1, false, doc_lines)
    local blocks = Document.parse_document(doc_lines)
    local ref = RequestId.from_block(blocks[1], http_buf, blocks)

    local body = '{"items":[{"sku":"X1"}]}'
    local resp = {
      id = "tg_2",
      name = "Search products",
      method = "GET",
      url = "https://api.example.com/api/products",
      status = 200,
      status_text = "OK",
      time = 150,
      headers = { ["content-type"] = "application/json" },
      raw_headers = "HTTP/2 200\nContent-Type: application/json\n\n",
      body = body,
      raw_body = body,
      request_ref = ref,
    }
    Store.add_response(resp)
    Session.select(resp)

    local suggestions = TestGen.generate(resp)
    local status_item = nil
    local to_insert = {}
    for _, s in ipairs(suggestions) do
      if s.expr == "status == 200" then
        status_item = s
      elseif s.selected then
        table.insert(to_insert, s.directive)
      end
    end
    assert_not_nil(status_item)
    assert_true(status_item.already_exists, "detects existing `# @assert status == 200`")
    assert_true(not status_item.selected, "existing assertion is unchecked")

    local ins = SourceEdit.insert_directives(resp, to_insert)
    assert_true(ins.ok and ins.inserted >= 1, "inserts non-duplicate assertions into originating block")

    -- Open interactive selector window and verify isolation + clean close
    TestGenView.open(resp)
    assert_true(TestGenView.winid ~= nil and vim.api.nvim_win_is_valid(TestGenView.winid), "selector window opened")
    assert_true(not Utils.is_http_document(TestGenView.bufnr), "selector buffer isolated from HTTP docs")
    TestGenView.close()
    assert_nil(TestGenView.winid, "selector closed cleanly")

    pcall(vim.api.nvim_buf_delete, http_buf, { force = true })
    Store.clear_history()
    Session.reset()
  end)
end)
