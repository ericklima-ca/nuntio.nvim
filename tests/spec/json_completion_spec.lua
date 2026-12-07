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
