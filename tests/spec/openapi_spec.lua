local Completion = require("nuntio.lsp.completion")
local Config = require("nuntio.config")
local Diagnostics = require("nuntio.lsp.diagnostics")
local Endpoints = require("nuntio.ui.endpoints")
local Hover = require("nuntio.lsp.hover")
local OpenApi = require("nuntio.openapi")
local OpenApiSpec = require("nuntio.openapi.spec")
local Utils = require("nuntio.utils")
local Yaml = require("nuntio.openapi.yaml")

local SAMPLE_OA3_YAML = [[
openapi: 3.0.3
info:
  title: Storefront API
  version: 1.4.0
servers:
  - url: https://api.store.example.com/v1
tags:
  - name: products
  - name: auth
security:
  - bearerAuth: []
components:
  securitySchemes:
    bearerAuth:
      type: http
      scheme: bearer
  parameters:
    TenantHeader:
      name: X-Tenant-Id
      in: header
      required: true
      description: Tenant identifier
      schema:
        type: string
  schemas:
    ProductCreate:
      type: object
      required:
        - name
        - price
      properties:
        name:
          type: string
          description: Display name of the product
        price:
          type: number
          description: Unit price in BRL
        category:
          type: string
          enum: [coffee, tea, gear]
          description: Catalog category
    RecursiveNode:
      type: object
      properties:
        id:
          type: string
          format: uuid
        parent:
          $ref: '#/components/schemas/RecursiveNode'
paths:
  /api/products:
    get:
      tags: [products]
      summary: List products
      description: Search and filter catalog items.
      parameters:
        - $ref: '#/components/parameters/TenantHeader'
        - name: q
          in: query
          required: false
          description: Search text
          schema:
            type: string
        - name: limit
          in: query
          required: true
          schema:
            type: integer
            default: 20
      responses:
        '200':
          description: Product list returned
    post:
      tags: [products]
      summary: Create product
      requestBody:
        required: true
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/ProductCreate'
      responses:
        '201':
          description: Product created
  /api/products/{id}:
    get:
      tags: [products]
      summary: Get product by ID
      parameters:
        - name: id
          in: path
          required: true
          schema:
            type: string
      responses:
        '200':
          description: Product details
    delete:
      tags: [products]
      summary: Legacy delete
      deprecated: true
      parameters:
        - name: id
          in: path
          required: true
          schema:
            type: string
      responses:
        '204':
          description: Deleted
]]

describe("OpenAPI: YAML/JSON Loading, Spec Parsing, $ref & Request Generation", function()
  it("decodes OpenAPI YAML via both active backend and pure-Lua fallback without external deps", function()
    local d1, e1 = Yaml.decode(SAMPLE_OA3_YAML)
    assert_nil(e1)
    assert_not_nil(d1)
    assert_eq(d1.openapi, "3.0.3")
    assert_eq(d1.info.title, "Storefront API")

    -- Explicitly test pure-Lua YAML subset fallback!
    local d2, e2 = Yaml.decode(SAMPLE_OA3_YAML, { force_lua = true })
    assert_nil(e2)
    assert_not_nil(d2)
    assert_eq(d2.openapi, "3.0.3")
    assert_eq(d2.info.title, "Storefront API")
    assert_not_nil(d2.paths["/api/products"])
    assert_eq(d2.paths["/api/products"].post.summary, "Create product")
    assert_eq(d2.components.schemas.ProductCreate.properties.category.enum[1], "coffee")
  end)

  it("parses OpenAPI 3.x with $ref, circular schemas, tags, security, and generates clean .http requests", function()
    local raw = Yaml.decode(SAMPLE_OA3_YAML, { force_lua = true })
    local spec, err = OpenApiSpec.parse(raw, "openapi.yaml")
    assert_nil(err)
    assert_not_nil(spec)
    assert_eq(spec.title, "Storefront API")
    assert_eq(spec.version, "1.4.0")
    assert_eq(spec.base_url, "https://api.store.example.com/v1")
    assert_eq(spec.base_path, "/v1")
    assert_eq(#spec.endpoints, 4)
    assert_eq(spec.tag_order[1], "products")

    -- Circular $ref resolves safely without infinite recursion
    local circ = OpenApiSpec.resolve_schema(raw, { ["$ref"] = "#/components/schemas/RecursiveNode" })
    assert_eq(circ.type, "object")
    assert_not_nil(circ.properties.id)

    -- Match endpoint across {{BASE}}, full URL with base_path, and path parameters
    local post_ep = OpenApiSpec.match_request(spec, "POST", "{{BASE}}/api/products")
    assert_not_nil(post_ep)
    assert_eq(post_ep.summary, "Create product")

    local get_id_ep = OpenApiSpec.match_request(spec, "GET", "https://api.store.example.com/v1/api/products/12345?verbose=1")
    assert_not_nil(get_id_ep)
    assert_eq(get_id_ep.path, "/api/products/{id}")

    -- Generate POST request skeleton (required fields first, security header, Content-Type)
    local post_lines = OpenApiSpec.generate_request_lines(post_ep, { base_url_var = "BASE" })
    local post_text = table.concat(post_lines, "\n")
    assert_true(post_text:find("### Create product", 1, true) ~= nil)
    assert_true(post_text:find("POST {{BASE}}/api/products", 1, true) ~= nil)
    assert_true(post_text:find("Authorization: Bearer {{token}}", 1, true) ~= nil)
    assert_true(post_text:find("Content-Type: application/json", 1, true) ~= nil)
    assert_true(post_text:find('"name": ""', 1, true) ~= nil)
    assert_true(post_text:find('"price": 0', 1, true) ~= nil)
    assert_true(post_text:find('"category": "coffee"', 1, true) ~= nil, "uses first enum value for category")

    -- Generate GET by ID request skeleton ({id} -> {{id}})
    local id_lines = OpenApiSpec.generate_request_lines(get_id_ep, { base_url_var = "BASE" })
    assert_true(table.concat(id_lines, "\n"):find("GET {{BASE}}/api/products/{{id}}", 1, true) ~= nil)

    -- Generate GET list request includes required header + required query param
    local list_ep = OpenApiSpec.match_request(spec, "GET", "{{BASE}}/api/products")
    local list_text = table.concat(OpenApiSpec.generate_request_lines(list_ep, { base_url_var = "BASE" }), "\n")
    assert_true(list_text:find("limit=20", 1, true) ~= nil, "includes required query param default")
    assert_true(list_text:find("X-Tenant-Id: {{x_tenant_id}}", 1, true) ~= nil, "includes required header param")
  end)

  it("parses Swagger 2.0 specifications seamlessly", function()
    local sw2 = {
      swagger = "2.0",
      info = { title = "Legacy API", version = "2.0" },
      host = "legacy.example.com",
      basePath = "/api",
      schemes = { "https" },
      definitions = {
        Order = {
          type = "object",
          required = { "sku" },
          properties = { sku = { type = "string", example = "ABC-1" } },
        },
      },
      paths = {
        ["/orders"] = {
          post = {
            summary = "Place order",
            parameters = {
              { ["in"] = "body", name = "body", required = true, schema = { ["$ref"] = "#/definitions/Order" } },
            },
            responses = { ["201"] = { description = "Created" } },
          },
        },
      },
    }
    local spec, err = OpenApiSpec.parse(sw2, "swagger.json")
    assert_nil(err)
    assert_eq(spec.base_url, "https://legacy.example.com/api")
    assert_eq(#spec.endpoints, 1)
    local req_text = table.concat(OpenApiSpec.generate_request_lines(spec.endpoints[1]), "\n")
    assert_true(req_text:find('"sku": "ABC-1"', 1, true) ~= nil, "resolves Swagger 2.0 #/definitions body schema")
  end)

  it("discovers specs, honors # @openapi directive, and integrates with LSP completion, hover, and diagnostics", function()
    OpenApi.clear()
    Config.setup({})

    local tmp_dir = vim.fn.tempname()
    vim.fn.mkdir(tmp_dir, "p")
    local spec_path = vim.fs.joinpath(tmp_dir, "openapi.yaml")
    Utils.write_file(spec_path, SAMPLE_OA3_YAML)

    -- Auto-discovery finds openapi.yaml
    assert_eq(OpenApi.discover_in_dir(tmp_dir), vim.fs.normalize(spec_path))

    -- Buffer with `# @openapi ./openapi.yaml`
    local http_file = vim.fs.joinpath(tmp_dir, "store.http")
    local buf = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_buf_set_name(buf, http_file)
    vim.api.nvim_set_option_value("filetype", "http", { buf = buf })

    local doc_lines = {
      "@BASE = https://api.store.example.com/v1",
      "# @openapi ./openapi.yaml",
      "",
      "### List products",
      "GET {{BASE}}/api/products?",
      "X-Tenant-Id: acme",
      "",
      "### Create product",
      "POST {{BASE}}/api/products",
      "Content-Type: application/json",
      "",
      "{",
      '  "name": "Espresso",',
      '  "price": "not-a-number",',
      '  "category": "invalid_cat"',
      "}",
      "",
      "### Deprecated delete",
      "DELETE {{BASE}}/api/products/99",
      "",
      "### Complete path line",
      "GET {{BASE}}/",
    }
    vim.api.nvim_buf_set_lines(buf, 0, -1, false, doc_lines)

    -- 1. LSP Completion: query params after `?`
    local q_comp = Completion.get_completions(buf, 4, #doc_lines[5])
    local q_labels = {}
    for _, it in ipairs(q_comp.items or {}) do q_labels[it.label] = true end
    assert_true(q_labels["q"] and q_labels["limit"], "completes OpenAPI query parameters")

    -- 2. LSP Completion: endpoint paths after `GET {{BASE}}/`
    local ep_comp = Completion.get_completions(buf, 21, #doc_lines[22])
    local ep_labels = {}
    for _, it in ipairs(ep_comp.items or {}) do ep_labels[it.label] = true end
    assert_true(ep_labels["/api/products"] and ep_labels["/api/products/{id}"], "completes GET OpenAPI paths")

    -- 3. LSP Completion: JSON request-body properties & enum values
    vim.api.nvim_buf_set_lines(buf, 14, 15, false, { '  "category": "' })
    local enum_comp = Completion.get_completions(buf, 14, #'  "category": "')
    local enum_labels = {}
    for _, it in ipairs(enum_comp.items or {}) do enum_labels[it.label] = true end
    assert_true(enum_labels["coffee"] and enum_labels["tea"] and enum_labels["gear"], "completes OpenAPI enum values")

    vim.api.nvim_buf_set_lines(buf, 14, 15, false, { '  "' })
    local prop_comp = Completion.get_completions(buf, 14, 3)
    local prop_labels = {}
    for _, it in ipairs(prop_comp.items or {}) do prop_labels[it.label] = true end
    assert_true(prop_labels["name"] and prop_labels["price"] and prop_labels["category"], "completes OpenAPI body properties")

    -- Restore line 15 for hover + diagnostics checks
    vim.api.nvim_buf_set_lines(buf, 14, 15, false, { '  "category": "invalid_cat"' })

    -- 4. LSP Hover: endpoint URL docs, HTTP method docs, and JSON body field docs
    local url_hover = Hover.get_hover(buf, 8, 18) -- cursor on `/api/products`
    assert_not_nil(url_hover)
    assert_true(url_hover.contents.value:find("Create product", 1, true) ~= nil, "hover on URL shows OpenAPI summary")

    local method_hover = Hover.get_hover(buf, 8, 1) -- cursor on `POST`
    assert_not_nil(method_hover)
    assert_true(method_hover.contents.value:find("HTTP Method: `POST`", 1, true) ~= nil, "hover on method keeps HTTP method doc")

    local field_hover = Hover.get_hover(buf, 12, 4) -- cursor on `"name": "Espresso"`
    assert_not_nil(field_hover)
    assert_true(field_hover.contents.value:find("Display name of the product", 1, true) ~= nil, "hover on JSON key shows OpenAPI property doc")

    -- 5. LSP Diagnostics: missing required query param, type mismatch, enum mismatch, deprecated endpoint
    Diagnostics.check(buf)
    local diags = vim.diagnostic.get(buf)
    local msgs = {}
    for _, d in ipairs(diags) do table.insert(msgs, d.message) end
    local joined = table.concat(msgs, "\n")
    assert_true(joined:find("missing required query parameter 'limit'", 1, true) ~= nil, "flags missing required query param: " .. joined)
    assert_true(joined:find("field 'price' expects type 'number'", 1, true) ~= nil, "flags JSON field type mismatch")
    assert_true(joined:find("not in enum", 1, true) ~= nil, "flags JSON enum mismatch")
    assert_true(joined:find("marked deprecated", 1, true) ~= nil, "flags deprecated endpoint")

    -- Verify templates like `{{my_price}}` do NOT trigger false type mismatch warnings
    vim.api.nvim_buf_set_lines(buf, 13, 15, false, { '  "price": {{my_price}},', '  "category": "coffee"' })
    Diagnostics.check(buf)
    local diags2 = vim.diagnostic.get(buf)
    for _, d in ipairs(diags2) do
      assert_true(not d.message:find("expects type 'number'", 1, true), "no false type warning on {{template}}")
      assert_true(not d.message:find("not in enum", 1, true), "no false enum warning on valid enum")
    end

    -- 6. Verify `:Nuntio` cmdline completions include new v1.2 subcommands
    dofile("plugin/nuntio.lua")
    local subs = vim.fn.getcompletion("Nuntio ", "cmdline")
    assert_true(vim.tbl_contains(subs, "endpoints"), "endpoints subcommand completable")
    assert_true(vim.tbl_contains(subs, "openapi"), "openapi subcommand completable")
    assert_true(vim.tbl_contains(subs, "explore"), "explore subcommand completable")
    assert_true(vim.tbl_contains(subs, "json_tree"), "json_tree subcommand completable")
    assert_true(vim.tbl_contains(subs, "generate_tests"), "generate_tests subcommand completable")

    -- 7. Smoke test Endpoints picker opens and closes cleanly
    local spec = OpenApi.get_for_buffer(buf)
    Endpoints.open_picker(spec, buf)
    vim.api.nvim_feedkeys(vim.api.nvim_replace_termcodes("<Esc>", true, false, true), "x", false)

    pcall(vim.api.nvim_buf_delete, buf, { force = true })
    pcall(vim.fn.delete, tmp_dir, "rf")
    OpenApi.clear()
  end)
end)
