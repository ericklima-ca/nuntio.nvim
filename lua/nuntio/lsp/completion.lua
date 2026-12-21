local Document = require("nuntio.parser.document")
local Env = require("nuntio.env")
local GrpcCompletion = require("nuntio.lsp.grpc_completion")
local OpenApi = require("nuntio.openapi")
local OpenApiSpec = require("nuntio.openapi.spec")
local RequestIndex = require("nuntio.parser.request_index")
local RequestPresets = require("nuntio.lsp.request_presets")
local ResponseCompletion = require("nuntio.lsp.response_completion")
local Sources = require("nuntio.lsp.sources")
local Store = require("nuntio.store")
local UsageIndex = require("nuntio.lsp.usage_index")

local M = {}

--- Format an item into an LSP CompletionItem
---@param label string
---@param kind integer
---@param detail? string
---@param doc? string
---@param insert_text? string
---@param is_snippet? boolean
---@return table
local function make_completion_item(label, kind, detail, doc, insert_text, is_snippet)
  local item = {
    label = label,
    kind = kind,
    detail = detail or "",
    insertText = insert_text or label,
    insertTextFormat = is_snippet and 2 or 1, -- 2 is Snippet, 1 is PlainText
  }
  if doc and doc ~= "" then
    item.documentation = {
      kind = "markdown",
      value = doc,
    }
  end
  return item
end

--- Completion item replacing `[start_col, end_col)` on line `lnum`
---@return table
local function make_edit_item(label, kind, detail, doc, new_text, lnum, start_col, end_col, sort_text, is_snippet)
  local item = make_completion_item(label, kind, detail, doc, new_text, is_snippet)
  item.insertText = nil
  item.filterText = new_text
  item.sortText = sort_text
  item.textEdit = {
    newText = new_text,
    range = {
      start = { line = lnum, character = start_col },
      ["end"] = { line = lnum, character = end_col },
    },
  }
  return item
end

--- Determine the request-block context of a line: method line, header
--- section, or body (and the request's method and URL).
---@param lines string[]
---@param lnum integer 0-based
---@return { on_delimiter: boolean, is_method_line: boolean, in_headers: boolean, in_body: boolean, method?: string, url?: string }
local function block_context(lines, lnum)
  local ctx = { on_delimiter = false, is_method_line = false, in_headers = false, in_body = false }
  for i = lnum, 0, -1 do
    local l = lines[i + 1] or ""
    if l:match("^###") then
      ctx.on_delimiter = i == lnum
      break
    end
    local method_word, url_rest = l:match("^%s*([A-Za-z]+)%s+(.*)$")
    local is_valid_m = method_word and (method_word == "GET" or method_word == "POST" or method_word == "PUT" or method_word == "PATCH" or method_word == "DELETE" or method_word == "HEAD" or method_word == "OPTIONS" or method_word == "GRPC")
    if is_valid_m then
      ctx.method = method_word
      ctx.url = vim.trim(url_rest or "")
      if i == lnum then
        ctx.is_method_line = true
      else
        -- A blank line between the method line (i) and the cursor (lnum) starts the body
        local saw_blank = false
        for j = i + 1, lnum - 1 do
          if (lines[j + 1] or ""):match("^%s*$") then
            saw_blank = true
            break
          end
        end
        ctx.in_body = saw_blank
        ctx.in_headers = not saw_blank
      end
      break
    end
  end
  return ctx
end

--- Percent-encode characters that would change query structure in a
--- parameter name taken from a decoded source (OpenAPI): `&`, `=`, `#`, `?`,
--- `+`, `%` and whitespace. Names learned from URLs are inserted as written.
---@param name string
---@return string
local function encode_query_name(name)
  return (name:gsub("[&=#?+%%%s]", function(ch) return string.format("%%%02X", ch:byte()) end))
end

--- Split a list-valued header into members, honoring quoted strings
--- (RFC 9110 §5.6.4): commas and semicolons inside `"..."` (with `\`
--- escapes) do not separate anything.
---@param line string
---@param value_start integer 0-based column where the header value begins
---@return { s: integer, e: integer }[] members 0-based `[s, e)` spans
---@return { s: integer, e: integer|nil }[] quotes 0-based quoted spans (`e` nil if unterminated)
local function scan_list(line, value_start)
  local members, quotes = {}, {}
  local member_start, in_quote, escaped = value_start, false, false
  for i = value_start + 1, #line do
    local ch = line:sub(i, i)
    if in_quote then
      if escaped then
        escaped = false
      elseif ch == "\\" then
        escaped = true
      elseif ch == '"' then
        in_quote = false
        quotes[#quotes].e = i -- exclusive end, just after the closing quote
      end
    elseif ch == '"' then
      in_quote = true
      quotes[#quotes + 1] = { s = i - 1 }
    elseif ch == "," then
      members[#members + 1] = { s = member_start, e = i - 1 }
      member_start = i
    end
  end
  members[#members + 1] = { s = member_start, e = #line }
  return members, quotes
end

local function in_quotes(quotes, pos)
  for _, q in ipairs(quotes) do
    if pos > q.s and (q.e == nil or pos < q.e) then return true end
  end
  return false
end

--- Replacement range of the active member of a comma-separated header value:
--- from after the previous `,` to before the next `,` or `;` outside quotes
--- (parameters such as `;q=0.9` belong to the member and are kept).
---@param line string
---@param value_start integer 0-based column where the header value begins
---@param col integer 0-based cursor column
---@return integer|nil start nil when the cursor is inside a quoted string
---@return integer finish
---@return string[] others Other members (lowercase, without parameters)
local function list_member_range(line, value_start, col)
  local members, quotes = scan_list(line, value_start)
  if in_quotes(quotes, col) then return nil, col, {} end
  local active
  for _, m in ipairs(members) do
    if col >= m.s and col <= m.e then active = m break end
  end
  active = active or members[#members]
  local start = active.s
  while start < col and line:sub(start + 1, start + 1):match("%s") do start = start + 1 end
  local finish = active.e
  for pos = col + 1, active.e do
    if line:sub(pos, pos) == ";" and not in_quotes(quotes, pos - 1) then
      finish = pos - 1
      break
    end
  end
  while finish > col and line:sub(finish, finish):match("%s") do finish = finish - 1 end
  local others = {}
  for _, m in ipairs(members) do
    if m ~= active then
      local text = line:sub(m.s + 1, m.e)
      local cut = text:find(";", 1, true)
      local bare = vim.trim(cut and text:sub(1, cut - 1) or text):lower()
      if bare ~= "" then others[#others + 1] = bare end
    end
  end
  return start, finish, others
end

--- Header names already present in the request block containing `lnum`.
local function block_header_names(lines, lnum)
  local present = {}
  local start = lnum
  while start > 0 and not (lines[start] or ""):match("^###") do start = start - 1 end
  for i = start + 1, #lines do
    local l = lines[i]
    if i > start + 1 and l:match("^###") then break end
    if i ~= lnum + 1 then
      local name = l:match("^%s*([%w_%-]+)%s*:")
      if name then present[name:lower()] = true end
    end
  end
  return present
end

--- Get completions for template variables {{...}}
---@param var_prefix string
---@param bufnr integer
---@param lines string[]
---@return table[]
local function get_variable_completions(var_prefix, bufnr, lines)
  local items = {}

  -- 1. Dynamic variables if typing $ or empty
  if var_prefix == "" or var_prefix:sub(1, 1) == "$" then
    for _, dyn in ipairs(Sources.dynamic_vars) do
      table.insert(items, make_completion_item(
        dyn.name,
        Sources.kinds.Variable,
        dyn.detail,
        dyn.doc,
        dyn.insert_text
      ))
    end
  end

  -- 2. Document variables (@var = value)
  local _, doc_vars = Document.parse_document(lines)
  for k, v in pairs(doc_vars or {}) do
    table.insert(items, make_completion_item(
      k,
      Sources.kinds.Variable,
      "Document Variable",
      ("**@" .. k .. "** = `" .. tostring(v) .. "`\n\n*Defined at top of file*"),
      k
    ))
  end

  -- 3. Environment variables (active environment)
  local buf_dir = vim.api.nvim_buf_get_name(bufnr)
  if buf_dir and buf_dir ~= "" then
    buf_dir = vim.fs.dirname(buf_dir)
  else
    buf_dir = vim.uv.cwd()
  end

  local cur_env = Env.get_current_env(bufnr)
  local env_vars = Env.resolve(buf_dir, bufnr)
  for k, v in pairs(env_vars or {}) do
    -- Skip internal keys
    if not k:match("^%$") and not doc_vars[k] then
      table.insert(items, make_completion_item(
        k,
        Sources.kinds.Variable,
        "Env: " .. cur_env,
        ("**" .. k .. "** = `" .. tostring(v) .. "`\n\n*From active environment: `" .. cur_env .. "`*"),
        k
      ))
    end
  end

  -- 4. Chained request response variables and metadata exports
  local blocks = Document.parse_document(lines)
  local request_index = RequestIndex.build(blocks)
  local request_names = vim.tbl_keys(request_index.names)
  table.sort(request_names)
  for _, req_name in ipairs(request_names) do
    local resolution = RequestIndex.resolve(request_index, req_name)
    if resolution.status == "resolved" then
      -- Base request response templates
      table.insert(items, make_completion_item(
        req_name .. ".response.body.$.",
        Sources.kinds.Reference,
        "Response Body JSON",
        "Reference JSON property from request **" .. req_name .. "**",
        req_name .. ".response.body.$."
      ))
      table.insert(items, make_completion_item(
        req_name .. ".response.headers.",
        Sources.kinds.Reference,
        "Response Header",
        "Reference header from request **" .. req_name .. "**",
        req_name .. ".response.headers."
      ))
      table.insert(items, make_completion_item(
        req_name .. ".response.status",
        Sources.kinds.Reference,
        "Response HTTP Status",
        "Reference HTTP status code from request **" .. req_name .. "**",
        req_name .. ".response.status"
      ))
    end
  end

  for _, block in ipairs(blocks) do
    -- Add metadata-declared variables (# @prompt, # @secret, # @env-json-key, # @env-header-key)
    if block.metadata then
      for _, meta_type in ipairs({ "prompt", "secret", "env-json-key", "env-header-key" }) do
        if block.metadata[meta_type] then
          for _, item in ipairs(block.metadata[meta_type]) do
            local vname = item:match("^([%w_%-]+)")
            if vname and vname ~= "" and not doc_vars[vname] then
              table.insert(items, make_completion_item(
                vname,
                Sources.kinds.Variable,
                "Metadata: " .. meta_type,
                "Declared by `# @" .. meta_type .. " " .. item .. "`",
                vname
              ))
            end
          end
        end
      end
    end
  end

  return items
end

--- Get list of local file completions for `< ./`
---@param bufnr integer
---@return table[]
local function get_file_completions(bufnr)
  local buf_path = vim.api.nvim_buf_get_name(bufnr)
  local dir = (buf_path and buf_path ~= "") and vim.fs.dirname(buf_path) or vim.uv.cwd()
  local items = {}

  local handle = vim.uv.fs_scandir(dir)
  if handle then
    while true do
      local name, ftype = vim.uv.fs_scandir_next(handle)
      if not name then break end
      if ftype == "file" and not name:match("^%.") then
        table.insert(items, make_completion_item(
          "./" .. name,
          Sources.kinds.File,
          "External payload file",
          "Include `" .. name .. "` as request body",
          "./" .. name
        ))
      end
    end
  end

  return items
end

--- Compute completion items for a position in buffer
---@param bufnr integer
---@param lnum integer 0-based line number
---@param col integer 0-based character column
---@return table
function M.get_completions(bufnr, lnum, col)
  local lines = vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
  local line = lines[lnum + 1] or ""
  local prefix = line:sub(1, col)

  local items = {}
  local blocks = Document.parse_document(lines)

  -- 0a. Response-aware chaining: {{name.response.body.$.<path>, .headers.<name>, ...
  --     Template contexts always take precedence, including inside `# @assert` lines.
  local chain_items = ResponseCompletion.chain_completions(bufnr, blocks, line, lnum, col)
  if chain_items then
    return { isIncomplete = true, items = chain_items }
  end

  -- 0b. Response-aware `# @assert` completion (subjects, JSONPath, headers, operators,
  --     observed values). Returns nil inside an open `{{` so variable completion runs.
  local assert_items = ResponseCompletion.assert_completions(
    bufnr, blocks, Document.get_block_at_line(blocks, lnum + 1), line, lnum, col)
  if assert_items then
    return { isIncomplete = true, items = assert_items }
  end

  -- 1. Check for template variable {{...}}
  local var_match = prefix:match("{{([%w_%.%-%$]*)$")
  if var_match then
    items = get_variable_completions(var_match, bufnr, lines)
    return { isIncomplete = false, items = items }
  end

  -- 2. Check for directive / metadata # @...
  if prefix:match("^%s*#%s*@?[%w_%-]*$") then
    local has_at = prefix:match("@")
    for _, dir in ipairs(Sources.directives) do
      local label = has_at and dir.name:gsub("^@", "") or dir.name
      local insert = has_at and dir.insert_text:gsub("^@", "") or dir.name
      table.insert(items, make_completion_item(
        label,
        Sources.kinds.Keyword,
        dir.detail,
        dir.doc,
        insert
      ))
    end
    return { isIncomplete = false, items = items }
  end

  -- 3. Check for external file include: < ./
  if prefix:match("^%s*<%s*%.?/?") then
    items = get_file_completions(bufnr)
    return { isIncomplete = false, items = items }
  end

  -- 4. Determine block context (method line, headers section, or request body)
  local ctx = block_context(lines, lnum)
  if ctx.on_delimiter then
    return { isIncomplete = false, items = items }
  end
  local in_headers, in_body, is_method_line = ctx.in_headers, ctx.in_body, ctx.is_method_line
  local req_method, req_url = ctx.method, ctx.url

  local snippet_prefix = prefix:match("^%s*(req:[%w%-]*)$")
  if snippet_prefix and not in_headers and not in_body and line:match("^%s*req:[%w%-]*$") then
    for _, sn in ipairs(Sources.request_snippets) do
      if vim.startswith(sn.name, snippet_prefix) then
        local item = make_edit_item(sn.name, Sources.kinds.Snippet, sn.detail, sn.doc,
          Sources.to_snippet(sn.template), lnum, #prefix - #snippet_prefix, #line, nil, true)
        item.filterText = sn.name
        table.insert(items, item)
      end
    end
    return { isIncomplete = false, items = items }
  end

  if line:match("^%s*$") then
    local block = Document.get_block_at_line(blocks, lnum + 1)
    local preset = RequestPresets.match_body(block)
    if preset and lnum + 1 >= block.start_line and lnum + 1 <= block.end_line then
      -- The separator must be above the edit so accepting it keeps the request headers intact.
      for i = block.icon_line + 1, lnum do
        if lines[i]:match("^%s*$") then
          local label = "Fill " .. preset.label .. " body"
          local item = make_edit_item(label, Sources.kinds.Snippet, "Request body preset", nil,
            Sources.to_snippet(RequestPresets.body_template(preset, 1)), lnum, 0, #line, nil, true)
          item.filterText = label
          return { isIncomplete = false, items = { item } }
        end
      end
    end
  end

  local origin_cache
  local function current_origin()
    if origin_cache == nil then origin_cache = UsageIndex.current_origin(bufnr, lines, lnum) or false end
    return origin_cache or nil
  end

  -- 5. Header value context: `Name: <value>`
  local header_name, header_val_prefix = prefix:match("^%s*([%w_%-]+)%s*:%s*(.*)$")
  if header_name and not is_method_line and not in_body then
    local h_lower = header_name:lower()
    local value_start = #prefix - #header_val_prefix
    local value_end
    local present = {} -- other members of a list-valued header
    local is_list = Sources.list_headers[h_lower] == true
    if is_list then
      -- `Accept: application/json, text/ht|ml` completes only the active member
      local others
      value_start, value_end, others = list_member_range(line, value_start, col)
      if not value_start then
        -- Inside a quoted string: there is no member to complete
        return { isIncomplete = false, items = {} }
      end
      for _, m in ipairs(others) do present[m] = true end
    else
      -- Replace the whole value under the cursor, up to a `;` parameter or the
      -- end of the line, so `applica|tion/xml` leaves no stale suffix
      value_end = ResponseCompletion.token_end(line, col, "[^;]")
      while value_end > col and line:sub(value_end, value_end):match("%s") do value_end = value_end - 1 end
    end
    local has_others = next(present) ~= nil
    local seen_values = {}
    local function add_one(label, detail, doc, sort_group)
      if seen_values[label] then return end
      seen_values[label] = true
      table.insert(items, make_edit_item(
        label, Sources.kinds.EnumMember, detail, doc, label, lnum, value_start, value_end,
        sort_group .. string.format("%03d", #items)))
    end
    local function add_value(label, detail, doc, sort_group)
      if not (is_list and has_others) then
        return add_one(label, detail, doc, sort_group)
      end
      -- Other members exist: offer individual members not already listed
      for member in label:gmatch("[^,]+") do
        member = vim.trim(member)
        local bare = vim.trim((member:gsub(";.*$", ""))):lower()
        if member ~= "" and not present[bare] then add_one(member, detail, doc, sort_group) end
      end
    end

    if h_lower == "content-type" or h_lower == "accept" then
      for _, mime in ipairs(Sources.mime_types) do
        add_value(mime.name, "MIME Media Type", mime.doc, "1")
      end
      if h_lower == "accept" then add_value("*/*", "MIME Media Type", "Any media type", "1") end
    elseif h_lower == "authorization" then
      for _, auth in ipairs(Sources.auth_schemes) do
        table.insert(items, make_edit_item(
          auth.name, Sources.kinds.EnumMember, "Auth Scheme", auth.doc, auth.insert_text,
          lnum, value_start, value_end, "1" .. string.format("%03d", #items)))
        seen_values[auth.insert_text] = true
      end
    end
    for _, v in ipairs(Sources.header_values[h_lower] or {}) do
      add_value(v[1], header_name .. " value", v[2], "1")
    end

    -- Values already used for this header in the document, other open .http buffers
    if in_headers then
      local used = UsageIndex.headers(bufnr, lines, current_origin())[UsageIndex.header_key(header_name)]
      if used then
        for _, value in ipairs(used.value_order) do
          if value ~= header_val_prefix then
            add_value(value, "Used in " .. UsageIndex.describe_origin(used.values[value]), nil, "0")
          end
        end
      end
    end

    if #items > 0 or Sources.header_values[h_lower] or h_lower == "content-type" or h_lower == "accept" or h_lower == "authorization" then
      return { isIncomplete = false, items = items }
    end
  end

  local oa_spec = OpenApi.get_for_buffer(bufnr)

  -- 5a. Reflection / local-schema gRPC service & method completions on GRPC request line
  local url_prefix = is_method_line and prefix:match("^%s*[A-Za-z]+%s+(.*)$") or nil
  if is_method_line and req_method == "GRPC" and url_prefix ~= nil then
    local grpc_res = GrpcCompletion.complete_target(bufnr, lines, lnum, col)
    if grpc_res then
      return grpc_res
    end
  end

  -- 5a'. OpenAPI endpoint path & query parameter completions on HTTP request line
  if is_method_line and oa_spec and req_method and req_method ~= "GRPC" and url_prefix ~= nil then
    -- Query parameter completions after `?` or `&`
    if url_prefix:find("?", 1, true) then
      local ep = OpenApiSpec.match_request(oa_spec, req_method, url_prefix)
      if ep and ep.parameters then
        local q_after = url_prefix:match("[?&]([%w_%-]*)$")
        if q_after ~= nil then
          for _, p in ipairs(ep.parameters) do
            if p.in_loc == "query" then
              local req_lbl = p.required and " (required)" or ""
              local detail = "Query param: " .. OpenApiSpec.describe_type(p.schema) .. req_lbl
              local doc = (p.description ~= "" and (p.description .. "\n\n") or "") .. "**Type**: `" .. OpenApiSpec.describe_type(p.schema) .. "`"
              table.insert(items, make_completion_item(
                p.name,
                Sources.kinds.Field,
                detail,
                doc,
                p.name .. "="
              ))
            end
          end
          -- Fall through: names used in documents and sent requests are merged below
        end
      end
    else
      -- Endpoint path completions matching typed HTTP method
      local typed_path = OpenApiSpec.extract_url_path(url_prefix, nil)
      local has_base_prefix = url_prefix:match("^{{[^}]+}}") ~= nil or url_prefix:match("^https?://") ~= nil
      local typed_after_slash = url_prefix:match("/([^/]*)$")
      for _, ep in ipairs(oa_spec.endpoints or {}) do
        if ep.method == req_method then
          local ep_tpl = ep.path:gsub("{([%w_%-]+)}", "{{%1}}")
          if typed_path == "" or ep.path:lower():find(typed_path:lower(), 1, true) or ep_tpl:lower():find(typed_path:lower(), 1, true) then
            local insert_path = ep_tpl
            if has_base_prefix and typed_after_slash and url_prefix:sub(-1) == "/" and ep_tpl:sub(1, 1) == "/" then
              insert_path = ep_tpl:sub(2)
            end
            local detail = (ep.summary ~= "" and ep.summary or ep.method) .. (ep.deprecated and " [deprecated]" or "")
            table.insert(items, make_completion_item(
              ep.path,
              Sources.kinds.Reference,
              detail,
              OpenApiSpec.format_endpoint_markdown(ep),
              insert_path
            ))
          end
        end
      end
      if #items > 0 then
        return { isIncomplete = false, items = items }
      end
    end
  end

  -- 5a'. Query parameter names and values used in documents and sent requests
  if is_method_line and url_prefix and url_prefix:find("?", 1, true) then
    local value_name, value_partial = url_prefix:match("[?&]([^&=?#]+)=([^&#]*)$")
    local name_partial = not value_name and url_prefix:match("[?&]([^&=?#]*)$") or nil
    if value_name or name_partial then
      local usage = UsageIndex.query_params(bufnr, lines, current_origin())
      if value_name then
        local start_col = col - #value_partial
        -- The value runs until the next `&`, `#` or whitespace
        local end_col = ResponseCompletion.token_end(line, col, "[^&#%s]")
        local seen = {}
        local ep = oa_spec and req_method and OpenApiSpec.match_request(oa_spec, req_method, url_prefix) or nil
        for _, p in ipairs((ep and ep.parameters) or {}) do
          if p.in_loc == "query" and p.name == value_name and p.schema and type(p.schema.enum) == "table" then
            for _, ev in ipairs(p.schema.enum) do
              local v = tostring(ev)
              if not seen[v] then
                seen[v] = true
                table.insert(items, make_edit_item(v, Sources.kinds.EnumMember, "OpenAPI enum (" .. value_name .. ")", p.description, v, lnum, start_col, end_col, "0" .. string.format("%03d", #items)))
              end
            end
          end
        end
        local entry = usage[UsageIndex.query_key(value_name)]
        if entry then
          for _, v in ipairs(entry.value_order) do
            if not seen[v] and v ~= value_partial then
              seen[v] = true
              table.insert(items, make_edit_item(v, Sources.kinds.Value, "Used in " .. UsageIndex.describe_origin(entry.values[v]), nil, v, lnum, start_col, end_col, "1" .. string.format("%03d", #items)))
            end
          end
        end
        return { isIncomplete = false, items = items }
      end

      local start_col = col - #name_partial
      -- The name runs until `=`, `&`, `#` or whitespace; keep an existing `=value`
      local end_col = ResponseCompletion.token_end(line, col, "[^=&#%s]")
      local has_value = line:sub(end_col + 1, end_col + 1) == "="
      local seen = {}
      for _, item in ipairs(items) do
        -- OpenAPI names (inserted above) are decoded: encode them for the URL
        local raw = encode_query_name(item.label)
        seen[UsageIndex.query_key(raw)] = true
        item.textEdit = {
          newText = has_value and raw or (raw .. "="),
          range = { start = { line = lnum, character = start_col }, ["end"] = { line = lnum, character = end_col } },
        }
        item.insertText = nil
        item.filterText = raw
      end
      local typed_here = {}
      for _, pair in ipairs(UsageIndex.query_pairs(url_prefix)) do typed_here[UsageIndex.query_key(pair.name)] = true end
      local names = vim.tbl_keys(usage)
      table.sort(names, function(a, b)
        if usage[a].count ~= usage[b].count then return usage[a].count > usage[b].count end
        return a < b
      end)
      for _, key in ipairs(names) do
        local entry = usage[key]
        if not seen[key] and (not typed_here[key] or key == UsageIndex.query_key(name_partial)) then
          seen[key] = true
          -- Label and insertion keep the name exactly as written in the URL
          -- (`category%26type` stays encoded); the decoded form is only shown
          local detail = "Query param · used in " .. UsageIndex.describe_origin(entry.origins)
          if entry.decoded ~= entry.name then detail = detail .. " · decoded: " .. entry.decoded end
          table.insert(items, make_edit_item(entry.name, Sources.kinds.Field, detail, nil, has_value and entry.name or (entry.name .. "="), lnum, start_col, end_col, "1" .. string.format("%03d", #items)))
        end
      end
      return { isIncomplete = false, items = items }
    end
  end

  -- 5b. Reflection / local-schema protobuf JSON body field & enum completions on GRPC blocks
  if in_body and req_method == "GRPC" then
    local grpc_body = GrpcCompletion.complete_body(bufnr, lines, lnum, col)
    if grpc_body then
      return grpc_body
    end
  end

  -- 5b'. OpenAPI JSON request-body property & enum completions
  if in_body and oa_spec and req_method and req_method ~= "GRPC" and req_url then
    local ep = OpenApiSpec.match_request(oa_spec, req_method, req_url)
    if ep and ep.request_body and ep.request_body.schema and type(ep.request_body.schema.properties) == "table" then
      local sch = ep.request_body.schema
      local props = sch.properties

      -- Enum value completion after `"field": "` or `"field": `
      local field_for_val = prefix:match('"([%w_%-]+)"%s*:%s*"?[%w_%-]*$')
      if field_for_val and props[field_for_val] and type(props[field_for_val].enum) == "table" then
        local in_quotes = prefix:match('"([%w_%-]+)"%s*:%s*"[%w_%-]*$') ~= nil
        for _, ev in ipairs(props[field_for_val].enum) do
          local ev_str = tostring(ev)
          local ins = in_quotes and ev_str or vim.json.encode(ev)
          table.insert(items, make_completion_item(
            ev_str,
            Sources.kinds.EnumMember,
            "OpenAPI enum (" .. field_for_val .. ")",
            props[field_for_val].description or "",
            ins
          ))
        end
        if #items > 0 then
          return { isIncomplete = false, items = items }
        end
      end

      -- Property key completion inside JSON object body
      if not prefix:find(":", 1, true) then
        local inside_quote = prefix:match('^%s*"[%w_%-]*$') ~= nil
        local req_set = {}
        for _, r in ipairs(sch.required or {}) do req_set[r] = true end
        local keys = vim.tbl_keys(props)
        table.sort(keys, function(a, b)
          local ra, rb = req_set[a] == true, req_set[b] == true
          if ra ~= rb then return ra end
          return a < b
        end)
        for _, k in ipairs(keys) do
          local prop = props[k]
          local req_tag = req_set[k] and " (required)" or ""
          local t_desc = OpenApiSpec.describe_type(prop)
          local default_val = vim.json.encode(OpenApiSpec.build_example_value(prop, 1))
          local ins = inside_quote and k or string.format('"%s": %s', k, default_val)
          local doc = (prop.description and prop.description ~= "" and (prop.description .. "\n\n") or "")
            .. "**Type**: `" .. t_desc .. "`" .. req_tag
          table.insert(items, make_completion_item(
            k,
            Sources.kinds.Property,
            t_desc .. req_tag,
            doc,
            ins
          ))
        end
        if #items > 0 then
          return { isIncomplete = false, items = items }
        end
      end
    end
  end

  -- 6. In headers section: offer OpenAPI endpoint header params + standard RFC header names
  if in_headers and not prefix:find(":") then
    if req_method == "GRPC" then
      local grpc_meta = {
        { name = "authorization", doc = "gRPC authentication metadata (e.g. `Bearer {{token}}`)" },
        { name = "x-request-id", doc = "Request correlation identifier" },
        { name = "x-api-key", doc = "API key authentication metadata" },
      }
      local seen_m = {}
      for _, m in ipairs(grpc_meta) do
        seen_m[m.name] = true
        table.insert(items, make_completion_item(
          m.name,
          Sources.kinds.Property,
          "gRPC Metadata",
          m.doc,
          m.name .. ": "
        ))
      end
      return { isIncomplete = false, items = items }
    end

    local seen_h = {}
    if oa_spec and req_method and req_url then
      local ep = OpenApiSpec.match_request(oa_spec, req_method, req_url)
      if ep and ep.parameters then
        for _, p in ipairs(ep.parameters) do
          if p.in_loc == "header" then
            seen_h[p.name:lower()] = true
            local req_lbl = p.required and " (required)" or ""
            table.insert(items, make_completion_item(
              p.name,
              Sources.kinds.Property,
              "OpenAPI Header" .. req_lbl,
              (p.description ~= "" and (p.description .. "\n\n") or "") .. "**Type**: `" .. OpenApiSpec.describe_type(p.schema) .. "`",
              p.name .. ": "
            ))
          end
        end
      end
    end
    -- Singleton headers already present in this request are not offered again
    local present = block_header_names(lines, lnum)
    for name in pairs(present) do
      if Sources.singleton_headers[name] then seen_h[name] = true end
    end
    for _, h in ipairs(Sources.headers) do
      if not seen_h[h.name:lower()] then
        seen_h[h.name:lower()] = true
        table.insert(items, make_completion_item(
          h.name,
          Sources.kinds.Property,
          "HTTP Request Header",
          h.doc,
          h.insert_text
        ))
      end
    end
    -- Custom headers discovered in this document and other open .http buffers
    for key, entry in pairs(UsageIndex.headers(bufnr, lines, current_origin())) do
      if not seen_h[key] then
        seen_h[key] = true
        local examples = {}
        for i = 1, math.min(3, #entry.value_order) do
          examples[#examples + 1] = "`" .. entry.value_order[i] .. "`"
        end
        table.insert(items, make_completion_item(
          entry.name,
          Sources.kinds.Property,
          "Custom header · used in " .. UsageIndex.describe_origin(entry.origins),
          #examples > 0 and ("**" .. entry.name .. "**\n\nValues seen: " .. table.concat(examples, ", ")) or nil,
          entry.name .. ": "
        ))
      end
    end
    return { isIncomplete = false, items = items }
  end

  -- 7. At beginning of block / method line: offer HTTP methods & snippets
  if is_method_line or prefix:match("^%s*([A-Za-z]*)$") then
    for _, m in ipairs(Sources.methods) do
      table.insert(items, make_completion_item(
        m.name,
        Sources.kinds.Method,
        m.detail,
        m.doc,
        m.insert_text
      ))
    end

    -- Add block delimiter snippet
    table.insert(items, make_completion_item(
      "### New Request",
      Sources.kinds.Snippet,
      "Request Block Delimiter",
      "Creates a new request section with ### delimiter",
      "### ${1:Request Name}\n${2:GET} ${3:https://api.example.com}\n\n",
      true
    ))

    -- Request snippets (authentication, JSON, pagination, uploads, forms)
    if not in_body and not in_headers then
      for _, sn in ipairs(Sources.request_snippets) do
        table.insert(items, make_completion_item(
          sn.name,
          Sources.kinds.Snippet,
          sn.detail,
          sn.doc,
          Sources.to_snippet(sn.template),
          true
        ))
      end
    end

    -- Add variable definition snippet
    table.insert(items, make_completion_item(
      "@var = value",
      Sources.kinds.Snippet,
      "Document Variable",
      "Declare an in-file variable at the top of the document",
      "@${1:variable} = ${2:value}\n",
      true
    ))
  end

  return { isIncomplete = false, items = items }
end

return M
