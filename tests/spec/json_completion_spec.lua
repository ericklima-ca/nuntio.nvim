local JsonCompletion = require("nuntio.parser.json_completion")
local JsonCursor = require("nuntio.parser.json_cursor")
local JsonPath = require("nuntio.parser.jsonpath")

describe("JSON completion", function()
  local body = [[
{
  "items": [
    {"id": 104, "price": 999, "manufacturer": {"name": "Apple"}},
    {"id": 105, "description": "Example"}
  ],
  "total": 150,
  "password": "do-not-show",
  "a.b": {"inside": false}
}
]]
  local tree = JsonCursor.parse_tree(body)

  local function labels(result)
    local out = {}
    for _, candidate in ipairs(result.candidates) do out[candidate.label] = candidate end
    return out
  end

  it("completes root and nested properties with prefix matching and safe replacement ranges", function()
    local root_query = "$."
    local root = labels(JsonCompletion.complete({
      tree = tree,
      expression = root_query,
      cursor_col = #root_query,
    }))
    assert_not_nil(root.items)
    assert_not_nil(root.total)
    assert_nil(root.password.preview:find("do-not-show", 1, true))

    local query = "$.items[0].pr"
    local nested = JsonCompletion.complete({ tree = tree, expression = query, cursor_col = #query })
    assert_eq(#nested.candidates, 1)
    assert_eq(nested.candidates[1].label, "price")
    assert_eq(query:sub(1, nested.replace_start), "$.items[0]")
    assert_eq(nested.replace_end, #query)
  end)

  it("offers bounded zero-based array indices and a wildcard", function()
    local query = "$.items["
    local result = JsonCompletion.complete({
      tree = tree,
      expression = query,
      cursor_col = #query,
      max_array_samples = 1,
    })
    assert_eq(result.candidates[1].label, "[0]")
    assert_eq(result.candidates[2].label, "[*]")
    assert_eq(#result.candidates, 2)

    local out_of_range = JsonCompletion.complete({
      tree = tree,
      expression = "$.items[3].",
      cursor_col = #("$.items[3]."),
    })
    assert_eq(#out_of_range.candidates, 0)
  end)

  it("merges wildcard properties and marks sampled coverage and mixed types", function()
    local query = "$.items[*]."
    local result = labels(JsonCompletion.complete({ tree = tree, expression = query, cursor_col = #query }))
    assert_eq(result.id.detail:find("2/2 sampled", 1, true) ~= nil, true)
    assert_eq(result.price.detail:find("1/2 sampled", 1, true) ~= nil, true)
    assert_eq(result.description.detail:find("1/2 sampled", 1, true) ~= nil, true)
  end)

  it("completes quoted special keys and basic jq pipelines", function()
    local query = "$['a.b']."
    local special = labels(JsonCompletion.complete({ tree = tree, expression = query, cursor_col = #query }))
    assert_not_nil(special.inside)

    local jq_query = ".items[] | ."
    local jq = labels(JsonCompletion.complete({
      tree = tree,
      expression = jq_query,
      cursor_col = #jq_query,
      dialect = "jq",
    }))
    assert_not_nil(jq.id)
    assert_not_nil(jq.description)

    local function_names = labels(JsonCompletion.complete({
      tree = tree,
      expression = ".items | le",
      cursor_col = #(".items | le"),
      dialect = "jq",
    }))
    assert_not_nil(function_names.length)
  end)

  it("supports dot-prefixed paths and infers jq pipeline paths relative to their output", function()
    local dot_query = ".items[0]."
    local dot = labels(JsonCompletion.complete({
      tree = tree,
      expression = dot_query,
      cursor_col = #dot_query,
    }))
    assert_not_nil(dot.manufacturer)
    assert_not_nil(dot.id)

    local jq_query = ".items[] | .manufacturer."
    local jq = labels(JsonCompletion.complete({
      tree = tree,
      expression = jq_query,
      cursor_col = #jq_query,
      dialect = "jq",
    }))
    assert_not_nil(jq.name)
    assert_nil(jq.id, "suggestions come from the manufacturer object, not the pipeline root")

    local chained_query = ".items[] | .manufacturer | ."
    local chained = labels(JsonCompletion.complete({
      tree = tree,
      expression = chained_query,
      cursor_col = #chained_query,
      dialect = "jq",
    }))
    assert_not_nil(chained.name)
    assert_nil(chained.id)
  end)

  it("replaces only the final jq pipeline stage including quoted pipe keys", function()
    local special_tree = JsonCursor.parse_tree('{"items":[{"manufacturer":{"name":"A"},"a|b":{"name":"B"}}]}')
    for _, query in ipairs({ ".items[] | .manufacturer | .na", '.items[] | .["a|b"] | .na' }) do
      local result = JsonCompletion.complete({ tree = special_tree, expression = query, cursor_col = #query, dialect = "jq" })
      assert_eq(#result.candidates, 1)
      assert_eq(result.candidates[1].label, "name")
      local applied = query:sub(1, result.replace_start) .. result.candidates[1].insert_text .. query:sub(result.replace_end + 1)
      assert_eq(applied, query:sub(1, -3) .. "name")
    end
  end)

  it("inserts special jq keys as property access at pipeline roots and nested paths", function()
    if vim.fn.executable("jq") ~= 1 then return end
    local Filter = require("nuntio.ui.filter")
    local keys = { "first-name", "first name", "first.name", 'first"name', "first|name" }
    local values = {}
    for i, key in ipairs(keys) do values[key] = i end
    local json = vim.json.encode({ items = { vim.tbl_extend("force", values, { nested = values }) } })
    local special_tree = JsonCursor.parse_tree(json)
    for _, query in ipairs({ ".items[] | .", ".items[] | .nested." }) do
      local result = JsonCompletion.complete({ tree = special_tree, expression = query, cursor_col = #query, dialect = "jq" })
      local candidates = labels(result)
      for i, key in ipairs(keys) do
        assert_not_nil(candidates[key], key)
        local applied = query:sub(1, result.replace_start) .. candidates[key].insert_text .. query:sub(result.replace_end + 1)
        local expected = (query == ".items[] | ." and ".items[] | ." or ".items[] | .nested") .. "[" .. vim.json.encode(key) .. "]"
        assert_eq(applied, expected)
        local ok, value = Filter.eval(json, applied)
        assert_true(ok, applied)
        assert_eq(vim.json.decode(value), i, applied)
        local finished = JsonCompletion.complete({ tree = special_tree, expression = applied, cursor_col = #applied, dialect = "jq" })
        assert_eq(#finished.candidates, 0, "a completed bracket key must not reopen property completion")
      end
    end
  end)

  it("samples nested wildcard stages without exhausting later stages", function()
    local nested_tree = JsonCursor.parse_tree('{"orders":[{"items":[{"id":1},{"id":2}]},{"items":[{"id":3}]}]}')
    local query = "$.orders[*].items[*]."
    local result = labels(JsonCompletion.complete({ tree = nested_tree, expression = query, cursor_col = #query, max_array_samples = 2 }))
    assert_not_nil(result.id)
    assert_true(result.id.detail:find("2/2 sampled of 3", 1, true) ~= nil, result.id.detail)
  end)

  it("does not turn invalid contexts into root suggestions", function()
    local invalid = JsonCompletion.complete({
      tree = tree,
      expression = "$.items[0].unknown??.",
      cursor_col = #"$.items[0].unknown??.",
    })
    assert_eq(#invalid.candidates, 0)
    assert_eq(invalid.status, "unsupported")
  end)

  it("bounds wildcard traversal and retains wildcard completion under a tight item limit", function()
    local items = {}
    for index = 1, 25 do
      local extra = index == 25 and ',"late_only":true' or ""
      items[index] = string.format('{"common":%d%s}', index, extra)
    end
    local large_tree = JsonCursor.parse_tree('{"items":[' .. table.concat(items, ",") .. ']}')
    local query = "$.items[*]."
    local result = JsonCompletion.complete({
      tree = large_tree,
      expression = query,
      cursor_col = #query,
      max_array_samples = 3,
      max_items = 1,
    })
    assert_eq(#result.candidates, 1)
    assert_not_nil(result.candidates[1].detail:find("of 25", 1, true))
    assert_true(result.candidates[1].label ~= "late_only")

    local indices = JsonCompletion.complete({
      tree = large_tree,
      expression = "$.items[1",
      cursor_col = #"$.items[1",
      max_array_samples = 20,
      max_items = 3,
    })
    assert_eq(indices.candidates[1].label, "[1]")
    assert_eq(indices.candidates[2].label, "[10]")
    assert_eq(indices.candidates[3].label, "[*]")

    local only_wildcard = JsonCompletion.complete({
      tree = large_tree,
      expression = "$.items[",
      cursor_col = #"$.items[",
      max_items = 1,
    })
    assert_eq(#only_wildcard.candidates, 1)
    assert_eq(only_wildcard.candidates[1].label, "[*]")
  end)

  it("distinguishes strict zero-based misses and incomplete expressions", function()
    local data = { items = { "first", "second", "third" }, flag = false }
    assert_eq(JsonPath.extract(data, "$.items[3]"), nil)
    assert_eq(JsonPath.extract(data, "$.items[2]"), "third")
    assert_eq(JsonPath.extract(data, "$.flag"), false)
    assert_eq(JsonPath.evaluate(data, "$.items[").status, "incomplete")
    assert_eq(JsonPath.evaluate(data, "$.missing").status, "no_matches")
  end)

  it("handles root arrays, empty arrays, primitive values, and cache invalidation", function()
    local root_array = JsonCursor.parse_tree("[1, false, null]")
    local indices = JsonCompletion.complete({ tree = root_array, expression = "$[", cursor_col = 2 })
    assert_eq(indices.candidates[1].label, "[0]")
    assert_eq(indices.candidates[2].label, "[1]")

    local empty = JsonCursor.parse_tree("{}")
    assert_eq(#JsonCompletion.complete({ tree = empty, expression = "$.", cursor_col = 2 }).candidates, 0)
    assert_eq(#JsonCompletion.complete({
      tree = JsonCursor.parse_tree('{"nothing": null}'),
      expression = "$.nothing.",
      cursor_col = #("$.nothing."),
    }).candidates, 0)

    local one = JsonCompletion.get_tree('{"x":1}', "cache-test")
    assert_true(one == JsonCompletion.get_tree('{"x":2}', "cache-test"))
    JsonCompletion.invalidate("cache-test")
    assert_true(one ~= JsonCompletion.get_tree('{"x":2}', "cache-test"))
  end)
end)
