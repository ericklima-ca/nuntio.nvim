local Completion = require("nuntio.parser.json_completion")
local Tokenizer = require("nuntio.parser.jq.tokenizer")

describe("jq contextual completion", function()
  local body = [[{"total":206,"itens":[{"nome_produto":"Salonpas","id_material":"4000691","url_site":"url","preco":12.9,"fabricante":{"nome":"Hisamitsu","pais":"Japao"},"estoques":[{"loja":"Manaus","quantidade":25}],"first-name":"X","password":"secret"}]}]]
  local tree = Completion.get_tree(body)

  local function complete(query, cursor)
    return Completion.complete({ tree = tree, expression = query, cursor_col = cursor or #query, dialect = "jq" })
  end

  local function labels(result)
    local out = {}
    for _, candidate in ipairs(result.candidates) do out[candidate.label] = candidate end
    return out
  end

  local function apply(query, result, candidate)
    return query:sub(1, result.replace_start) .. candidate.insert_text .. query:sub(result.replace_end + 1)
  end

  it("tokenizes incomplete syntax with byte ranges and quoted delimiters", function()
    local text = '.["é|x"] |= map({x: "a\\"|b",'
    local tokens = Tokenizer.tokenize(text)
    local pipe
    for _, token in ipairs(tokens) do
      assert_eq(text:sub(token.start + 1, token.finish), token.text)
      if token.text == "|=" then pipe = token end
    end
    assert_not_nil(pipe)
    assert_eq(pipe.start, #'.["é|x"] ')
    assert_nil(Tokenizer.tokenize(string.rep(".", 4097)))
  end)

  it("resolves product, manufacturer, stock and constructor scopes", function()
    local cases = {
      { ".itens | map(.", "nome_produto", "total" },
      { ".itens | map_values(.", "nome_produto", "total" },
      { ".itens | map(.fabricante.", "pais", "nome_produto" },
      { ".itens | map({", "nome_produto", "total" },
      { ".itens | map({name: .", "nome_produto", "total" },
      { ".itens[] | select(.", "preco", "total" },
      { ".itens | map(select(.", "preco", "total" },
      { ".itens[] | select(.preco > 10 and .", "preco", "total" },
      { ".itens | sort_by(.", "preco", "total" },
      { ".itens | group_by(.", "preco", "total" },
      { ".itens | unique_by(.", "preco", "total" },
      { ".itens | min_by(.", "preco", "total" },
      { ".itens | max_by(.", "preco", "total" },
      { ".itens | any(.", "preco", "total" },
      { ".itens | all(.", "preco", "total" },
      { ".itens | map(select(.preco > 10) | {", "preco", "total" },
      { ".itens | map(.estoques | map({", "loja", "preco" },
      { ".itens | map({stock: (.estoques | map(.", "loja", "preco" },
      { ".itens |= map({", "preco", "total" },
      { ".itens[].fabricante |= {", "pais", "total" },
      { ".itens = {", "total", "preco" },
      { ".itens[] | .fabricante | .nome = .", "pais", "total" },
      { "{itens: (.itens | map({", "preco", "total" },
      { ".itens | sort_by(.preco) | map({", "preco", "total" },
      { ".itens | unique_by(.preco) | map({", "preco", "total" },
      { ".itens | min_by(.preco) | .", "preco", "total" },
      { ".itens | max_by(.preco) | .", "preco", "total" },
      { ".itens | map({nome_produto, id_material}) | map({", "id_material", "preco" },
      { ".itens | map({product: {", "nome_produto", "total" },
    }
    for _, case in ipairs(cases) do
      local result = labels(complete(case[1]))
      assert_not_nil(result[case[2]], case[1])
      assert_nil(result[case[3]], case[1])
    end
  end)

  it("deduplicates shorthand keys without hiding keys in nested or renamed values", function()
    local result = labels(complete(".itens | map({nome_produto, id_material,"))
    assert_nil(result.nome_produto)
    assert_nil(result.id_material)
    assert_not_nil(result.url_site)
    assert_not_nil(labels(complete(".itens | map({nome_produto, nested: {")).nome_produto)
    assert_not_nil(labels(complete(".itens | map({name: .nome_produto, other: .")).nome_produto)
    assert_nil(labels(complete(".itens | map({")).password.preview:find("secret", 1, true))
    local renamed = labels(complete(".itens | map({name: .password}) | map({"))
    assert_eq(renamed.name.preview, "[masked]")
  end)

  it("replaces partial keys at the cursor while preserving closing delimiters", function()
    local query = ".itens | map({nome_pr})"
    local cursor = #".itens | map({nome_pr"
    local result = complete(query, cursor)
    assert_eq(apply(query, result, labels(result).nome_produto), ".itens | map({nome_produto})")
    local middle = #".itens | map({nome_"
    result = complete(query, middle)
    assert_eq(apply(query, result, labels(result).nome_produto), ".itens | map({nome_produto})")
  end)

  it("uses byte offsets for unicode partial keys and quoted pipeline segments", function()
    local special_tree = Completion.get_tree('{"a|b":[{"éclair":1,"id":2}]}')
    local query = '.["a|b"] | map({écl})'
    local cursor = #'.["a|b"] | map({é'
    local result = Completion.complete({ tree = special_tree, expression = query, cursor_col = cursor, dialect = "jq" })
    local candidate = labels(result)["éclair"]
    assert_not_nil(candidate)
    assert_eq(apply(query, result, candidate), '.["a|b"] | map({"éclair": .["éclair"]})')
  end)

  it("reports bounded coverage across function argument traversals", function()
    local many = Completion.get_tree('{"itens":[{"fabricante":{"nome":"A"}},{"fabricante":{"nome":"B"}},{"fabricante":{"pais":"C"}}]}')
    local query = ".itens | map(.fabricante."
    local result = Completion.complete({ tree = many, expression = query, cursor_col = #query, dialect = "jq", max_array_samples = 2 })
    local candidates = labels(result)
    assert_not_nil(candidates.nome)
    assert_not_nil(candidates.nome.detail:find("2/2 sampled of 3", 1, true))
    assert_nil(candidates.pais)
  end)

  it("completes jq indices and iterators within functions", function()
    local query = ".itens | map(.estoques[0])"
    local result = complete(query, #".itens | map(.estoques[0")
    local candidates = labels(result)
    assert_not_nil(candidates["[0]"])
    assert_not_nil(candidates["[]"])
    assert_eq(apply(query, result, candidates["[]"]), ".itens | map(.estoques[])")
    assert_not_nil(labels(complete(".itens | map(.estoques[0].")).loja)
  end)

  it("resolves indices against synthetic transformed arrays", function()
    local query = ".itens | map({id_material}) | .[0]."
    local completion = complete(query)
    local result = labels(completion)
    assert_not_nil(result.id_material)
    assert_nil(result.total)
    if vim.fn.executable("jq") == 1 then
      local output = vim.fn.system({ "jq", "-c", query .. "id_material" }, body)
      assert_eq(vim.v.shell_error, 0, output)
      assert_eq(vim.trim(output), '"4000691"')
    end
  end)

  it("does not infer positions after sorting, deduplication, or filtering", function()
    local json = '{"items":[{"price":20,"expensive":true},{"price":10,"cheap":true}]}'
    local source = Completion.get_tree(json)
    local function candidates(query)
      return labels(Completion.complete({ tree = source, expression = query, dialect = "jq" }))
    end
    for _, query in ipairs({
      ".items | sort_by(.price) | .[0].",
      ".items | unique_by(.price) | .[0].",
      ".items | map(select(.price < 15)) | .[0].",
      ".items | map(select(.price < 15) | {price, cheap}) | .[0].",
      ".items | sort_by(.price) | map(.) | .[0].",
      ".items | map(select(.price < 15)) | map(.) | .[0].",
      ".items | sort_by(.price) | getpath([0]).",
      ".items | map(.values[]) | .[0].",
    }) do
      assert_eq(next(candidates(query)), nil, query)
    end
    local indices = candidates(".items | sort_by(.price) | .[")
    assert_nil(indices["[0]"])
    assert_not_nil(indices["[]"])
    assert_nil(candidates(".items | sort_by(.price) | has(")["0"])
    assert_nil(candidates(".items | sort_by(.price) | getpath([")["0"])
    local keys = candidates(".items | sort_by(.price) | .[] | .")
    assert_not_nil(keys.expensive)
    assert_not_nil(keys.cheap)
    assert_not_nil(candidates(".items | map(select(.price < 15)) | map({").price)
    assert_not_nil(candidates(".items[0].").expensive, "source tree must remain unchanged")
    assert_not_nil(candidates(".items | map({price}) | .[0].").price, "stable map positions remain available")
    if vim.fn.executable("jq") == 1 then
      for _, query in ipairs({
        ".items | sort_by(.price) | .[0].cheap",
        ".items | map(select(.price < 15)) | .[0].cheap",
      }) do
        local output = vim.fn.system({ "jq", "-c", query }, json)
        assert_eq(vim.v.shell_error, 0, output)
        assert_eq(vim.trim(output), "true", query)
      end
    end
  end)

  it("declines output inference for object values with uncertain cardinality", function()
    local json = '{"items":[{"values":[{"first":1},{"second":2}]}]}'
    local source = Completion.get_tree(json)
    for _, query in ipairs({
      ".items | map({value: .values[]}) | .[0].value.",
      ".items | map({value: (.values[] | select(.first))}) | .[0].value.",
      ".items | map({value: .missing}) | .[0].",
    }) do
      local result = Completion.complete({ tree = source, expression = query, dialect = "jq" })
      assert_eq(#result.candidates, 0, query)
    end
    if vim.fn.executable("jq") == 1 then
      local output = vim.fn.system({ "jq", "-c", ".items | map({value: .values[]}) | .[1].value.second" }, json)
      assert_eq(vim.v.shell_error, 0, output)
      assert_eq(vim.trim(output), "2")
    end
  end)

  it("preserves element suggestions but not positions for expanding map arguments", function()
    local json = '{"items":[{"values":[{"first":1},{"second":2}]}]}'
    local source = Completion.get_tree(json)
    local function candidates(query)
      return labels(Completion.complete({ tree = source, expression = query, dialect = "jq" }))
    end
    assert_nil(next(candidates(".items | map(.values[]) | .[0].")))
    local elements = candidates(".items | map(.values[]) | .[] | .")
    assert_not_nil(elements.first)
    assert_not_nil(elements.second)
    assert_nil(next(candidates(".items | map(.values | sort_by(.first)) | .[0][0].")))
  end)

  it("preserves separate map output streams and declines unknown group membership", function()
    local streamed = Completion.get_tree('{"groups":[[{"first":1}],[{"second":2},{"second_only":3}]]}')
    local query = ".groups[] | map(.) | .[1]."
    local result = Completion.complete({ tree = streamed, expression = query, cursor_col = #query, dialect = "jq" })
    local candidates = labels(result)
    assert_not_nil(candidates.second_only)
    assert_nil(candidates.first)
    assert_nil(candidates.second)
    if vim.fn.executable("jq") == 1 then
      local output = vim.fn.system({ "jq", "-c", query .. "second_only" },
        '{"groups":[[{"first":1}],[{"second":2},{"second_only":3}]]}')
      assert_eq(vim.v.shell_error, 0, output)
      assert_eq(vim.trim(output), "null\n3")
    end

    local grouped = ".itens | group_by(.preco) | .[] | ."
    local unknown = Completion.complete({ tree = tree, expression = grouped, cursor_col = #grouped, dialect = "jq" })
    assert_eq(#unknown.candidates, 0)
    assert_eq(unknown.status, "unsupported")
  end)

  it("inserts only a quoted key when replacing an explicit constructor key", function()
    local query = ".itens | map({first: .id_material})"
    local cursor = #".itens | map({first"
    local result = complete(query, cursor)
    local candidate = labels(result)["first-name"]
    assert_not_nil(candidate)
    assert_eq(candidate.insert_text, '"first-name"')
    local completed = apply(query, result, candidate)
    assert_eq(completed, '.itens | map({"first-name": .id_material})')
    if vim.fn.executable("jq") == 1 then
      local output = vim.fn.system({ "jq", "-c", completed }, body)
      assert_eq(vim.v.shell_error, 0, output)
      assert_eq(vim.trim(output), '[{"first-name":"4000691"}]')
    end
  end)

  it("completes literal has and getpath arguments without changing their meaning", function()
    local cases = {
      { "has(", "itens", '"itens")', "true" },
      { 'has("it', "itens", '"itens")', "true" },
      { 'getpath(["itens", 0, "fabricante", "pa', "pais", '"pais"])', '"Japao"' },
      { 'getpath(["itens", ', "0", "0])", nil },
    }
    for _, case in ipairs(cases) do
      local result = complete(case[1])
      local candidate = labels(result)[case[2]]
      assert_not_nil(candidate, case[1])
      local query = apply(case[1], result, candidate)
      assert_true(query:sub(-#candidate.insert_text) == candidate.insert_text)
      local suffix = case[3]:sub(#candidate.insert_text + 1)
      if vim.fn.executable("jq") == 1 then
        local output = vim.fn.system({ "jq", "-c", query .. suffix }, body)
        assert_eq(vim.v.shell_error, 0, query .. suffix .. ": " .. output)
        if case[4] then assert_eq(vim.trim(output), case[4]) end
      end
    end
    assert_eq(#complete('.itens | map("foo').candidates, 0)
    assert_eq(#complete(".itens | # ignored .").candidates, 0)
    assert_nil(labels(complete('getpath(["itens", "'))["0"])
  end)

  it("does not guess schemas for unsupported syntax or generator overloads", function()
    for _, query in ipairs({
      ".itens | unknown | .", ".itens | unknown(.", ".itens | any(.[]; .",
      ".itens | map(.preco + .", ".itens | map(\"abc.",
      ".itens |= map(.) | .",
      string.rep("(", 65) .. ".",
    }) do
      assert_eq(#complete(query).candidates, 0, query)
    end
    local generator = ".itens | any(.[]; .preco > 1)"
    assert_eq(#complete(generator, #".itens | any(.").candidates, 0)
    local special_tree = Completion.get_tree('{"foobar":{"leak":1}}')
    local query = ".foo bar."
    assert_eq(#Completion.complete({ tree = special_tree, expression = query, dialect = "jq" }).candidates, 0)
  end)

  it("generates jq-safe entries for special and unicode keys", function()
    if vim.fn.executable("jq") ~= 1 then
      print("  SKIP jq special-key integration: jq not installed")
      return
    end
    local values = {}
    local keys = { "first name", "first-name", "first.name", 'quote"x', "back\\slash",
      "pipe|x", "é", "123", "if", "line\nbreak" }
    for index, key in ipairs(keys) do values[key] = index end
    local json = vim.json.encode({ box = values })
    local special_tree = Completion.get_tree(json)
    for index, key in ipairs(keys) do
      for _, prefix in ipairs({ ".box.", ".box | {" }) do
        local result = Completion.complete({ tree = special_tree, expression = prefix, cursor_col = #prefix, dialect = "jq" })
        local candidate = labels(result)[key]
        assert_not_nil(candidate, key)
        local query = apply(prefix, result, candidate) .. (prefix:sub(-1) == "{" and "}" or "")
        local output = vim.fn.system({ "jq", "-c", query }, json)
        assert_eq(vim.v.shell_error, 0, query .. ": " .. output)
        local expected = prefix:sub(-1) == "{" and { [key] = index } or index
        assert_true(vim.deep_equal(vim.json.decode(output), expected), query)
      end
    end
  end)

  it("executes applied shorthand, nested and special-key completions with jq", function()
    if vim.fn.executable("jq") ~= 1 then
      print("  SKIP jq integration: jq not installed")
      return
    end
    local cases = {
      { ".itens | map({nome_pr", "nome_produto", "})", '[{"nome_produto":"Salonpas"}]' },
      { ".itens | map({first", "first-name", "})", '[{"first-name":"X"}]' },
      { ".itens | map(.fabricante.no", "nome", ")", '["Hisamitsu"]' },
      { ".itens | map(.estoques | map({lo", "loja", "}))", '[[{"loja":"Manaus"}]]' },
      { ".itens |= map({id_mat", "id_material", "})", '{"total":206,"itens":[{"id_material":"4000691"}]}' },
    }
    for _, case in ipairs(cases) do
      local result = complete(case[1])
      local candidate = labels(result)[case[2]]
      assert_not_nil(candidate, case[1])
      local query = apply(case[1], result, candidate) .. case[3]
      local output = vim.fn.system({ "jq", "-c", query }, body)
      assert_eq(vim.v.shell_error, 0, query .. ": " .. output)
      assert_eq(vim.trim(output), case[4], query)
    end
  end)
end)
