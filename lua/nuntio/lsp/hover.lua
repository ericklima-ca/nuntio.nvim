local Document = require("nuntio.parser.document")
local Dynamic = require("nuntio.parser.dynamic")
local Env = require("nuntio.env")
local Format = require("nuntio.ui.format")
local Grpc = require("nuntio.grpc")
local GrpcCompletion = require("nuntio.lsp.grpc_completion")
local OpenApi = require("nuntio.openapi")
local OpenApiSpec = require("nuntio.openapi.spec")
local RequestId = require("nuntio.request_id")
local RequestIndex = require("nuntio.parser.request_index")
local Sources = require("nuntio.lsp.sources")
local Store = require("nuntio.store")

local M = {}

--- Find if cursor (0-based col) falls inside {{...}} on the line
---@param line string
---@param col integer
---@return string|nil var_name
local function find_template_var_at_col(line, col)
  -- 1-based index for Lua strings
  local c = col + 1
  for start_idx, var_name, end_idx in line:gmatch("()%{%{([^{}]+)%}()") do
    if c >= start_idx and c <= end_idx then
      return vim.trim(var_name)
    end
  end
  return nil
end

--- Get hover tooltip for a position in buffer
---@param bufnr integer
---@param lnum integer 0-based
---@param col integer 0-based
---@return table|nil
function M.get_hover(bufnr, lnum, col)
  local lines = vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
  local blocks = Document.parse_document(lines)
  local request_ctx = {
    index = RequestIndex.build(blocks, RequestId.source_for_buffer(bufnr)),
    all_blocks = blocks,
    bufnr = bufnr,
  }
  local line = lines[lnum + 1] or ""
  local buf_dir = vim.api.nvim_buf_get_name(bufnr)
  if buf_dir and buf_dir ~= "" then
    buf_dir = vim.fs.dirname(buf_dir)
  else
    buf_dir = vim.uv.cwd()
  end

  -- 1. Check if hovering inside {{...}}
  local var_name = find_template_var_at_col(line, col)
  if var_name then
    -- 1a. Dynamic generator {{$...}}
    if var_name:sub(1, 1) == "$" then
      for _, dyn in ipairs(Sources.dynamic_vars) do
        if var_name:match("^" .. vim.pesc(dyn.name)) then
          local preview = Dynamic.eval(dyn.name)
          local sample = preview and tostring(preview) or "generated value"
          local doc = dyn.doc .. "\n\n- **Evaluated now**: `" .. sample .. "`"
          return {
            contents = {
              kind = "markdown",
              value = doc,
            },
          }
        end
      end
    end

    -- 1b. Chained request variable {{req.response.body.$.path}}
    local req_name, ref_part, ref_target = var_name:match("^([%w_%-]+)%.(response)%.(.*)$")
    if not req_name then
      req_name, ref_part, ref_target = var_name:match("^([%w_%-]+)%.(request)%.(.*)$")
    end
    if req_name then
      local resolution = RequestIndex.resolve(request_ctx.index, req_name)
      if resolution.status == "ambiguous" then
        local locations = {}
        for _, candidate in ipairs(resolution.candidates) do
          table.insert(locations, tostring(candidate.line))
        end
        return { contents = { kind = "markdown", value = string.format(
          "### Ambiguous Request Reference: `%s`\nDeclared at lines %s.",
          req_name,
          table.concat(locations, " and ")
        ) } }
      elseif resolution.status == "undefined" then
        return { contents = { kind = "markdown", value = "### Undefined Request Reference: `" .. req_name .. "`\nNo matching request declaration exists in this document." } }
      end

      local declaration = resolution.declaration
      local block = declaration.block
      local resp = Store.get_by_name(req_name, request_ctx)
      if ref_part == "request" then
        local request = resp and resp.request_snapshot
        local doc = table.concat({
          "### Request Reference",
          "- **Name**: `" .. req_name .. "`",
          "- **Method**: `" .. (block.method or "GET") .. "`",
          "- **URL template**: `" .. (block.url or "") .. "`",
          "- **Declaration**: line " .. tostring(declaration.line),
          "- **Request snapshot**: " .. (request and "available" or "not executed"),
        }, "\n")
        return { contents = { kind = "markdown", value = doc } }
      elseif resp then
        local status_desc = Grpc.is_grpc(resp) and Format.format_status(resp, false) or ("HTTP " .. tostring(resp.status))
        local doc = table.concat({
          "### Request Chain Reference",
          "- **Name**: `" .. req_name .. "`",
          "- **Method**: `" .. (block.method or "GET") .. "`",
          "- **URL template**: `" .. (block.url or "") .. "`",
          "- **Declaration**: line " .. tostring(declaration.line),
          "- **Response**: available (" .. status_desc .. ")",
          "- **Path**: `" .. (ref_target or "body") .. "`",
        }, "\n")
        return { contents = { kind = "markdown", value = doc } }
      else
        local doc = table.concat({
          "### Request Chain Variable",
          "- **Producer Request**: `" .. req_name .. "`",
          "- **Method**: `" .. (block.method or "GET") .. "`",
          "- **URL template**: `" .. (block.url or "") .. "`",
          "- **Declaration**: line " .. tostring(declaration.line),
          "- **Status**: *Pending execution (may run automatically when referenced)*",
          "- **Target Path**: `" .. (ref_target or "body") .. "`",
        }, "\n")
        return { contents = { kind = "markdown", value = doc } }
      end
    end

    -- 1c. Document Variable (@var = value)
    local _, doc_vars = Document.parse_document(lines)
    if doc_vars and doc_vars[var_name] ~= nil then
      local doc = table.concat({
        "### Document Variable: `" .. var_name .. "`",
        "- **Value**: `" .. tostring(doc_vars[var_name]) .. "`",
        "- **Source**: In-file declaration (`@" .. var_name .. "` at top of file)",
      }, "\n")
      return { contents = { kind = "markdown", value = doc } }
    end

    -- 1d. Environment Variable
    local cur_env = Env.get_current_env(bufnr)
    local env_vars = Env.resolve(buf_dir, bufnr)
    if env_vars and env_vars[var_name] ~= nil then
      local doc = table.concat({
        "### Environment Variable: `" .. var_name .. "`",
        "- **Value**: `" .. tostring(env_vars[var_name]) .. "`",
        "- **Active Environment**: `" .. cur_env .. "`",
        "- **Priority Hierarchy**: Merged from `http-client.env.json` / `http-client.private.env.json` / `.env`",
      }, "\n")
      return { contents = { kind = "markdown", value = doc } }
    end

    -- 1e. Metadata Declared Variable (# @prompt, # @secret, # @env-json-key, # @env-header-key)
    for _, b in ipairs(blocks) do
      if b.metadata then
        if b.metadata["env-json-key"] then
          for _, item in ipairs(b.metadata["env-json-key"]) do
            local vn, path = item:match("^([%w_%-]+)%s*=?%s*(.*)$")
            if vn == var_name then
              local req_title = b.name or (b.metadata and b.metadata.name) or b.method .. " " .. b.url
              local doc = table.concat({
                "### Dynamic Environment Variable: `" .. var_name .. "`",
                "- **Declared By**: `# @env-json-key " .. item .. "`",
                "- **Producer Request**: `" .. req_title .. "`",
                "- **Path**: `" .. path .. "`",
                "- **Behavior**: Automatically extracted from JSON response into session environment",
              }, "\n")
              return { contents = { kind = "markdown", value = doc } }
            end
          end
        end
        if b.metadata["env-header-key"] then
          for _, item in ipairs(b.metadata["env-header-key"]) do
            local vn, header = item:match("^([%w_%-]+)%s*=?%s*(.*)$")
            if vn == var_name then
              local req_title = b.name or (b.metadata and b.metadata.name) or b.method .. " " .. b.url
              local doc = table.concat({
                "### Dynamic Header Variable: `" .. var_name .. "`",
                "- **Declared By**: `# @env-header-key " .. item .. "`",
                "- **Producer Request**: `" .. req_title .. "`",
                "- **Header**: `" .. header .. "`",
                "- **Behavior**: Automatically extracted from response header into session environment",
              }, "\n")
              return { contents = { kind = "markdown", value = doc } }
            end
          end
        end
        if b.metadata["prompt"] then
          for _, item in ipairs(b.metadata["prompt"]) do
            local vn, prompt_text = item:match("^([%w_%-]+)%s*(.*)$")
            if vn == var_name then
              local doc = table.concat({
                "### Interactive Prompt Variable: `" .. var_name .. "`",
                "- **Prompt Message**: `" .. (prompt_text ~= "" and prompt_text or var_name) .. "`",
                "- **Behavior**: Prompts interactively in Neovim before request execution",
              }, "\n")
              return { contents = { kind = "markdown", value = doc } }
            end
          end
        end
        if b.metadata["secret"] then
          for _, item in ipairs(b.metadata["secret"]) do
            local vn, prompt_text = item:match("^([%w_%-]+)%s*(.*)$")
            if vn == var_name then
              local doc = table.concat({
                "### Interactive Secret Variable: `" .. var_name .. "`",
                "- **Prompt Message**: `" .. (prompt_text ~= "" and prompt_text or var_name) .. "`",
                "- **Behavior**: Prompts with masked password input before request execution (never stored on disk)",
              }, "\n")
              return { contents = { kind = "markdown", value = doc } }
            end
          end
        end
      end
    end

    -- Undefined variable
    local doc = table.concat({
      "### Undefined Variable: `" .. var_name .. "`",
      "No matching variable found in active environment `" .. cur_env .. "` or in-file `@` declarations.",
      "",
      "To resolve, define it in:",
      "1. `http-client.env.json` or `.env`",
      "2. Top of this file: `@`" .. var_name .. " = <value>",
      "3. Directives: `# @env-json-key " .. var_name .. " = <path>`",
    }, "\n")
    return { contents = { kind = "markdown", value = doc } }
  end

  -- 2. Check for ### Shared block
  if line:match("^###%s*Shared") then
    local doc = table.concat({
      "### Shared Configuration Block",
      "Headers and variables declared under `### Shared` are automatically merged into every request executed in this file.",
      "",
      "- **Headers**: Injected into all requests unless overridden on the individual request.",
      "- **Variables**: Merged into the document scope.",
      "- **Execution Guard**: This block cannot be run directly (does not send HTTP requests).",
    }, "\n")
    return { contents = { kind = "markdown", value = doc } }
  end

  -- 3. Check for directive # @...
  local directive_name = line:match("^%s*#%s*(@?[%w_%-]+)")
  if directive_name then
    if not directive_name:match("^@") then directive_name = "@" .. directive_name end
    for _, dir in ipairs(Sources.directives) do
      if dir.name == directive_name then
        return {
          contents = {
            kind = "markdown",
            value = "### Directive: `" .. dir.name .. "`\n\n" .. dir.doc,
          },
        }
      end
    end
  end

  -- 4. Check for HTTP request line (method word vs OpenAPI endpoint URL)
  local m_start, m_end, method, url_part = line:find("^%s*([A-Z]+)%s+(.*)$")
  if method then
    local c = col + 1
    -- If cursor is past the method keyword on the URL/path, prefer gRPC schema or OpenAPI endpoint docs when available
    if c > (m_start + #method) and url_part and url_part ~= "" then
      if method == "GRPC" then
        local grpc_hover = GrpcCompletion.hover_target(bufnr, lines, lnum, col)
        if grpc_hover then
          return grpc_hover
        end
      end
      local oa_spec = OpenApi.get_for_buffer(bufnr)
      if oa_spec then
        local ep = OpenApiSpec.match_request(oa_spec, method, url_part)
        if ep then
          return {
            contents = {
              kind = "markdown",
              value = OpenApiSpec.format_endpoint_markdown(ep),
            },
          }
        end
      end
    end

    for _, m in ipairs(Sources.methods) do
      if m.name == method then
        local heading = m.name == "GRPC" and "### Protocol: `GRPC`" or ("### HTTP Method: `" .. m.name .. "`")
        return {
          contents = {
            kind = "markdown",
            value = heading .. "\n\n" .. m.doc,
          },
        }
      end
    end
  end

  -- 5. Check for HTTP Header name
  local header = line:match("^%s*([%w_%-]+)%s*:")
  if header then
    for _, h in ipairs(Sources.headers) do
      if h.name:lower() == header:lower() then
        return {
          contents = {
            kind = "markdown",
            value = "### HTTP Header: `" .. h.name .. "`\n\n" .. h.doc,
          },
        }
      end
    end
  end

  -- 6. Check for OpenAPI JSON request-body property hover
  local json_key = line:match('^%s*"([%w_%-]+)"%s*:')
  if json_key then
    local oa_spec = OpenApi.get_for_buffer(bufnr)
    if oa_spec then
      local blocks = Document.parse_document(lines)
      local block = Document.get_block_at_line(blocks, lnum + 1)
      if block and not block.is_shared then
        local ep = OpenApiSpec.match_request(oa_spec, block.method, block.url)
        local sch = ep and ep.request_body and ep.request_body.schema
        local prop = sch and sch.properties and sch.properties[json_key]
        if prop then
          local is_req = false
          for _, r in ipairs(sch.required or {}) do
            if r == json_key then is_req = true; break end
          end
          local doc_lines = {
            string.format("### Schema Field: `%s`", json_key),
            string.format("- **Endpoint**: `%s %s`", ep.method, ep.path),
            string.format("- **Type**: `%s`", OpenApiSpec.describe_type(prop)),
            string.format("- **Required**: %s", is_req and "Yes" or "No"),
          }
          if prop.default ~= nil and prop.default ~= vim.NIL then
            table.insert(doc_lines, "- **Default**: `" .. tostring(prop.default) .. "`")
          end
          if prop.example ~= nil and prop.example ~= vim.NIL then
            table.insert(doc_lines, "- **Example**: `" .. tostring(prop.example) .. "`")
          end
          if prop.description and prop.description ~= "" then
            table.insert(doc_lines, "")
            table.insert(doc_lines, prop.description)
          end
          return {
            contents = {
              kind = "markdown",
              value = table.concat(doc_lines, "\n"),
            },
          }
        end
      end
    end
  end

  return nil
end

return M
