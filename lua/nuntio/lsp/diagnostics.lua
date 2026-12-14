local Assertions = require("nuntio.assertions")
local Config = require("nuntio.config")
local Document = require("nuntio.parser.document")
local Grpc = require("nuntio.grpc")
local HeaderChecks = require("nuntio.lsp.header_checks")
local RequestIndex = require("nuntio.parser.request_index")
local Env = require("nuntio.env")
local Load = require("nuntio.load")
local LoadData = require("nuntio.load.data")
local OpenApi = require("nuntio.openapi")
local OpenApiAuth = require("nuntio.openapi.auth")
local OpenApiSpec = require("nuntio.openapi.spec")
local Scenario = require("nuntio.load.scenario")

local M = {}

local diag_ns = vim.api.nvim_create_namespace("nuntio_lsp_diagnostics")

--- Extract all defined prompt/secret/env-key variables declared in metadata
---@param blocks NuntioBlock[]
---@return table<string, boolean>
local function get_metadata_declared_vars(blocks)
  local declared = {}
  for _, b in ipairs(blocks) do
    if b.metadata then
      for _, meta_type in ipairs({ "prompt", "secret", "env-json-key", "env-header-key" }) do
        if b.metadata[meta_type] then
          for _, item in ipairs(b.metadata[meta_type]) do
            local var_name = item:match("^([%w_%-]+)")
            if var_name and var_name ~= "" then
              declared[var_name] = true
            end
          end
        end
      end
    end
  end
  return declared
end

--- Get all named requests declared in the document
---@param blocks NuntioBlock[]
---@return table<string, boolean>
local function get_named_requests(blocks)
  local names = {}
  for _, b in ipairs(blocks) do
    if b.metadata and b.metadata.name then
      names[b.metadata.name] = true
    end
    if b.name and b.name ~= "" then
      names[b.name] = true
    end
  end
  return names
end

--- Run diagnostic checks on a buffer
---@param bufnr integer
function M.check(bufnr)
  if not vim.api.nvim_buf_is_valid(bufnr) then return end

  local lines = vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
  local blocks, doc_vars, plans = Document.parse_document(lines)
  local request_index = RequestIndex.build(blocks)
  local diagnostics = {}

  local buf_path = vim.api.nvim_buf_get_name(bufnr)
  local buf_dir = (buf_path and buf_path ~= "") and vim.fs.dirname(buf_path) or vim.uv.cwd()

  local env_vars = Env.resolve(buf_dir, bufnr)
  local meta_vars = get_metadata_declared_vars(blocks)
  local named_requests = get_named_requests(blocks)
  local validation_cfg = Config.get().validation or {}
  local has_data = false
  local scenario_names = {}
  local oa_url_directive = nil
  local shared_block = Document.find_shared_block(blocks)
  for _, list in ipairs({ blocks, plans }) do
    for _, b in ipairs(list) do
      if b.metadata and b.metadata["data"] then
        has_data = true
      end
      local header = b.metadata and b.metadata["scenario"] and Scenario.parse_header(b.metadata["scenario"][1])
      if header then
        scenario_names[header.name] = true
      end
    end
  end

  --- Flag the rest of a directive line from `col` (1-based) onwards
  local function flag(l_idx, line, col, message)
    table.insert(diagnostics, {
      bufnr = bufnr,
      lnum = l_idx,
      end_lnum = l_idx,
      col = col - 1,
      end_col = #line,
      severity = vim.diagnostic.severity.ERROR,
      source = "nuntio",
      message = message,
    })
  end

  --- Match `# @<name> ...` exactly (not a longer directive with the same prefix)
  local function directive(line, name)
    local col, rest = line:match("^%s*#%s*@" .. name:gsub("%-", "%%-") .. "()(.*)$")
    if col and (rest == "" or rest:match("^%s")) then
      return col, rest
    end
    return nil
  end

  local function semantic_diagnostic(line_idx, col, end_col, message)
    table.insert(diagnostics, {
      bufnr = bufnr,
      lnum = line_idx,
      end_lnum = line_idx,
      col = col,
      end_col = end_col,
      severity = vim.diagnostic.severity.ERROR,
      source = "nuntio",
      message = message,
    })
  end

  if validation_cfg.enabled ~= false and validation_cfg.duplicate_names ~= false then
    for _, duplicate in ipairs(RequestIndex.get_duplicates(request_index)) do
      for _, declaration in ipairs(duplicate.declarations) do
        local conflicts = {}
        for _, other in ipairs(duplicate.declarations) do
          if other ~= declaration then table.insert(conflicts, tostring(other.line)) end
        end
        local line = (declaration.line or 1) - 1
        semantic_diagnostic(
          line,
          declaration.col or 0,
          (declaration.col or 0) + #duplicate.name,
          string.format("Duplicate request name '%s'. Conflicting declaration at line %s.", duplicate.name, table.concat(conflicts, " and "))
        )
      end
    end
  end

  local seen_reference_diagnostics = {}
  local function check_reference(line_idx, name, start_col)
    local resolution = RequestIndex.resolve(request_index, name)
    if resolution.status == "resolved" then return end

    local message
    if resolution.status == "ambiguous" then
      local locations = {}
      for _, candidate in ipairs(resolution.candidates) do
        table.insert(locations, tostring(candidate.line))
      end
      message = string.format("Ambiguous request reference '%s'. Found %d matching declarations at lines %s.", name, #locations, table.concat(locations, " and "))
    else
      message = string.format("Undefined request reference '%s'. No matching request declaration exists in this document.", name)
    end

    local key = line_idx .. ":" .. start_col .. ":" .. message
    if not seen_reference_diagnostics[key] then
      seen_reference_diagnostics[key] = true
      semantic_diagnostic(line_idx, start_col, start_col + #name, message)
    end
  end

  if validation_cfg.enabled ~= false and validation_cfg.ambiguous_references ~= false then
    for lnum, line in ipairs(lines) do
      local line_idx = lnum - 1
      if not line:match("^%s*#") or line:match("^%s*#%s*@") then
        for start_col, name in line:gmatch("{{%s*()([%w_%-]+)%.response%.") do
          check_reference(line_idx, name, start_col - 1)
        end
        for start_col, name in line:gmatch("{{%s*()([%w_%-]+)%.request%.") do
          check_reference(line_idx, name, start_col - 1)
        end
      end
    end
  end

  for lnum, line in ipairs(lines) do
    local l_idx = lnum - 1 -- 0-based for LSP diagnostics

    -- 0. Load scenarios: # @scenario, # @steps, # @think, # @load-mix
    local col, rest = directive(line, "scenario")
    if col then
      local _, err = Scenario.parse_header(rest)
      if err then flag(l_idx, line, col, "Invalid @scenario: " .. err) end
    end
    col, rest = directive(line, "steps")
    if col then
      local names = Scenario.split_names(rest)
      if #names == 0 then
        flag(l_idx, line, col, "Invalid @steps: list request names, e.g. # @steps login -> browse")
      end
      for _, name in ipairs(names) do
        local resolution = RequestIndex.resolve(request_index, name)
        if resolution.status == "ambiguous" then
          flag(l_idx, line, col, "Invalid @steps: ambiguous request '" .. name .. "'")
        elseif not named_requests[name] then
          flag(l_idx, line, col, "Invalid @steps: unknown request '" .. name .. "' (name it with # @name " .. name .. ")")
        end
      end
    end
    col, rest = directive(line, "think")
    if col then
      local _, err = Scenario.parse_think(rest)
      if err then flag(l_idx, line, col, "Invalid @think: " .. err) end
    end
    col, rest = directive(line, "load-mix")
    if col then
      local names = Scenario.split_names(rest)
      if #names == 0 then
        flag(l_idx, line, col, "Invalid @load-mix: list scenario names, e.g. # @load-mix browse checkout")
      end
      for _, name in ipairs(names) do
        if not scenario_names[name] then
          flag(l_idx, line, col, "Invalid @load-mix: unknown scenario '" .. name .. "'")
        end
      end
    end

    -- 0a. Validate `# @load` options and `# @data` files
    local load_col, load_expr = line:match("^%s*#%s*@load()(.*)$")
    if load_col and (load_expr == "" or load_expr:match("^%s")) then
      local _, err = Load.parse_options(vim.split(vim.trim(load_expr), "%s+", { trimempty = true }))
      if err then
        table.insert(diagnostics, {
          bufnr = bufnr,
          lnum = l_idx,
          end_lnum = l_idx,
          col = load_col - 1,
          end_col = #line,
          severity = vim.diagnostic.severity.ERROR,
          source = "nuntio",
          message = "Invalid @load: " .. err,
        })
      end
    end

    local data_col, data_expr = line:match("^%s*#%s*@data()(.*)$")
    if data_col and (data_expr == "" or data_expr:match("^%s")) then
      local spec, err = LoadData.parse_directive(data_expr)
      if spec then
        local abs_path = spec.path:match("^/") and spec.path or vim.fs.joinpath(buf_dir, spec.path)
        if not vim.uv.fs_stat(vim.fs.normalize(abs_path)) then
          err = "data file not found: '" .. spec.path .. "'"
        end
      end
      if err then
        table.insert(diagnostics, {
          bufnr = bufnr,
          lnum = l_idx,
          end_lnum = l_idx,
          col = data_col - 1,
          end_col = #line,
          severity = vim.diagnostic.severity.ERROR,
          source = "nuntio",
          message = "Invalid @data: " .. err,
        })
      end
    end

    -- 0c. Validate `# @openapi` directive (missing local files, malformed URLs, or remote auth/trust state)
    local oa_col, oa_expr = directive(line, "openapi")
    if oa_col then
      local oa_target = vim.trim(oa_expr or "")
      if oa_target == "" then
        flag(l_idx, line, oa_col, "Invalid @openapi: specify a local file path or HTTP(S) URL")
      elseif OpenApi.is_url(oa_target) then
        local parsed_oa, url_err = OpenApiAuth.parse_url(oa_target)
        if not parsed_oa then
          table.insert(diagnostics, {
            bufnr = bufnr,
            lnum = l_idx,
            end_lnum = l_idx,
            col = oa_col - 1,
            end_col = #line,
            severity = vim.diagnostic.severity.WARN,
            source = "nuntio-openapi",
            message = "Invalid @openapi URL: " .. tostring(url_err),
          })
        elseif not oa_url_directive then
          oa_url_directive = { l_idx = l_idx, line = line, col = oa_col, url = oa_target }
        end
      else
        local abs_spec = OpenApi.resolve_path(oa_target, buf_dir)
        if not vim.uv.fs_stat(abs_spec) then
          flag(l_idx, line, oa_col, "Invalid @openapi: specification file not found: '" .. oa_target .. "'")
        end
      end
    end

    -- 0d. Validate local gRPC schema directives (`# @proto`, `# @proto-import`, `# @protoset`)
    for _, schema_dir in ipairs({
      { key = "proto", kind = "file", label = "a .proto file path" },
      { key = "proto-import", kind = "directory", label = "an import directory path" },
      { key = "protoset", kind = "file", label = "a binary protoset file path" },
    }) do
      local sc_col, sc_expr = directive(line, schema_dir.key)
      if sc_col then
        local owner = Document.get_block_at_line(blocks, lnum)
        local sc_target = vim.trim(sc_expr or "")
        if owner and not owner.is_shared and not Grpc.is_grpc(owner) then
          table.insert(diagnostics, {
            bufnr = bufnr,
            lnum = l_idx,
            end_lnum = l_idx,
            col = sc_col - 1,
            end_col = #line,
            severity = vim.diagnostic.severity.ERROR,
            source = "nuntio",
            code = "grpc-schema-on-http",
            message = string.format("Directive '# @%s' is gRPC-only and not supported on HTTP requests", schema_dir.key),
          })
        elseif sc_target == "" then
          table.insert(diagnostics, {
            bufnr = bufnr,
            lnum = l_idx,
            end_lnum = l_idx,
            col = sc_col - 1,
            end_col = #line,
            severity = vim.diagnostic.severity.ERROR,
            source = "nuntio",
            code = "grpc-invalid-schema",
            message = string.format("Invalid @%s: specify %s", schema_dir.key, schema_dir.label),
          })
        elseif not sc_target:find("{{", 1, true) then
          local norm = vim.fs.normalize(sc_target)
          local is_abs = norm:match("^/") ~= nil or norm:match("^[A-Za-z]:[/\\]") ~= nil
          local abs_path = is_abs and norm or vim.fs.normalize(vim.fs.joinpath(buf_dir, sc_target))
          local stat = vim.uv.fs_stat(abs_path)
          if not stat then
            table.insert(diagnostics, {
              bufnr = bufnr,
              lnum = l_idx,
              end_lnum = l_idx,
              col = sc_col - 1,
              end_col = #line,
              severity = vim.diagnostic.severity.ERROR,
              source = "nuntio",
              code = "grpc-missing-schema",
              message = string.format("Invalid @%s: %s not found: '%s'", schema_dir.key, schema_dir.kind, sc_target),
            })
          elseif stat.type ~= schema_dir.kind then
            table.insert(diagnostics, {
              bufnr = bufnr,
              lnum = l_idx,
              end_lnum = l_idx,
              col = sc_col - 1,
              end_col = #line,
              severity = vim.diagnostic.severity.ERROR,
              source = "nuntio",
              code = "grpc-invalid-schema",
              message = string.format("Invalid @%s: expected a %s, got %s: '%s'", schema_dir.key, schema_dir.kind, tostring(stat.type), sc_target),
            })
          end
        end
        if schema_dir.key == "proto-import" and owner and not owner.is_shared and Grpc.is_grpc(owner) then
          local has_proto = (owner.metadata and owner.metadata["proto"] and #owner.metadata["proto"] > 0)
            or (shared_block and shared_block.metadata and shared_block.metadata["proto"] and #shared_block.metadata["proto"] > 0)
          if not has_proto then
            table.insert(diagnostics, {
              bufnr = bufnr,
              lnum = l_idx,
              end_lnum = l_idx,
              col = sc_col - 1,
              end_col = #line,
              severity = vim.diagnostic.severity.WARN,
              source = "nuntio",
              code = "grpc-unused-proto-import",
              message = "Invalid @proto-import: requires at least one # @proto directive on this request or in ### Shared",
            })
          end
        end
      end
    end

    -- 0b. Validate `# @assert` syntax (protocol-aware when owning block is GRPC)
    local assert_col, assert_expr = line:match("^%s*#%s*@assert()(.*)$")
    if assert_col and (assert_expr == "" or assert_expr:match("^%s")) then
      local owner = Document.get_block_at_line(blocks, lnum)
      local proto = (owner and Grpc.is_grpc(owner)) and "grpc" or "http"
      local _, err = Assertions.parse_for_protocol(assert_expr, proto)
      if err then
        table.insert(diagnostics, {
          bufnr = bufnr,
          lnum = l_idx,
          end_lnum = l_idx,
          col = assert_col - 1,
          end_col = #line,
          severity = vim.diagnostic.severity.ERROR,
          source = "nuntio",
          message = "Invalid @assert: " .. err,
        })
      end
    end

    -- Skip comment lines (lines starting with # or //)
    if not (line:match("^%s*#") or line:match("^%s*//")) then
      -- 1. Check for missing external body files: `< ./file.json` or `file = < ./file.pdf`
      -- Only check lines that look like a body include (< path) or multipart field (= < path)
      local start_c, rel_path, end_c = line:match("()<%s*([%w_%-%./]+)()")
      if rel_path then
        rel_path = rel_path:gsub(";.*$", ""):gsub("%s+$", "")
        -- Only treat as file path if it starts with ./ or / or has an extension
        if rel_path:match("^%./") or rel_path:match("^/") or rel_path:match("%.%w+$") then
          local abs_path = vim.fs.normalize(vim.fs.joinpath(buf_dir, rel_path))
          if not vim.uv.fs_stat(abs_path) then
            table.insert(diagnostics, {
              bufnr = bufnr,
              lnum = l_idx,
              end_lnum = l_idx,
              col = (start_c or 1) - 1,
              end_col = (end_c or #line) - 1,
              severity = vim.diagnostic.severity.ERROR,
              source = "nuntio",
              message = "External file not found: '" .. rel_path .. "'",
            })
          end
        end
      end

      -- 2. Check for undefined template variables `{{var}}`
      for start_c, var_name, end_c in line:gmatch("()%{%{([^{}]+)%}()") do
        local v = vim.trim(var_name)
        -- Allow dynamic variables (start with $)
        local is_dynamic = v:sub(1, 1) == "$"

        -- Allow document variables
        local is_doc = doc_vars and doc_vars[v] ~= nil

        -- Allow environment variables
        local is_env = env_vars and env_vars[v] ~= nil

        -- Allow metadata-declared variables (# @prompt, # @secret, # @env-json-key, # @env-header-key)
        local is_meta = meta_vars[v] == true

        -- Allow load test data columns when the document declares # @data
        local is_data = has_data and v:match("^data%.") ~= nil

        -- Allow chained request references: <req_name>.response...
        local is_chain = false
        local req_prefix = v:match("^([%w_%-]+)%.response%.") or v:match("^([%w_%-]+)%.request%.")
        if req_prefix then
          is_chain = true
        end

        if not (is_dynamic or is_doc or is_env or is_meta or is_chain or is_data) then
          table.insert(diagnostics, {
            bufnr = bufnr,
            lnum = l_idx,
            end_lnum = l_idx,
            col = start_c - 1,
            end_col = end_c - 1,
            severity = vim.diagnostic.severity.WARN,
            source = "nuntio",
            message = "Undefined variable '{{" .. v .. "}}'. Define it in http-client.env.json, .env, or @" .. v .. " = <val>",
          })
        end
      end

      -- 3. Check for empty request target: line with method but nothing else
      local m_word = line:match("^%s*([A-Za-z]+)%s*$")
      local is_http_m = m_word and (m_word == "GET" or m_word == "POST" or m_word == "PUT" or m_word == "PATCH" or m_word == "DELETE" or m_word == "HEAD" or m_word == "OPTIONS")
      if is_http_m then
        table.insert(diagnostics, {
          bufnr = bufnr,
          lnum = l_idx,
          end_lnum = l_idx,
          col = 0,
          end_col = #line,
          severity = vim.diagnostic.severity.ERROR,
          source = "nuntio",
          message = "Missing target URL for HTTP " .. m_word .. " request",
        })
      elseif m_word == "GRPC" then
        table.insert(diagnostics, {
          bufnr = bufnr,
          lnum = l_idx,
          end_lnum = l_idx,
          col = 0,
          end_col = #line,
          severity = vim.diagnostic.severity.ERROR,
          source = "nuntio",
          message = "Missing target for GRPC request (expected host:port/package.Service/Method)",
        })
      end
    end
  end

  -- 3a. Static gRPC diagnostics (never performs network calls or reflection)
  for _, b in ipairs(blocks) do
    if not b.is_shared and Grpc.is_grpc(b) then
      local req_l_idx = (b.icon_line or b.start_line) - 1
      local req_line = lines[req_l_idx + 1] or ""

      if b.http_version and b.http_version ~= "" then
        table.insert(diagnostics, {
          bufnr = bufnr,
          lnum = req_l_idx,
          end_lnum = req_l_idx,
          col = 0,
          end_col = #req_line,
          severity = vim.diagnostic.severity.ERROR,
          source = "nuntio",
          code = "grpc-http-version",
          message = string.format("HTTP version suffix '%s' is not allowed on GRPC request lines", b.http_version),
        })
      end

      if b.url and b.url ~= "" then
        local ok_target, target_err = Grpc.validate_target_template(b.url)
        if not ok_target then
          table.insert(diagnostics, {
            bufnr = bufnr,
            lnum = req_l_idx,
            end_lnum = req_l_idx,
            col = 0,
            end_col = #req_line,
            severity = vim.diagnostic.severity.ERROR,
            source = "nuntio",
            code = "grpc-invalid-target",
            message = "Invalid gRPC target: " .. tostring(target_err),
          })
        end
      end

      -- Unsupported directives declared directly on the GRPC block
      for ln = b.start_line, math.min(b.end_line, #lines) do
        local d_line = lines[ln] or ""
        local d_col, d_name = d_line:match("^%s*#%s*@()([A-Za-z0-9_%-]+)")
        if d_col and d_name then
          local ok_dir, dir_reason = Grpc.check_directive(d_name)
          if not ok_dir then
            table.insert(diagnostics, {
              bufnr = bufnr,
              lnum = ln - 1,
              end_lnum = ln - 1,
              col = d_col - 1,
              end_col = #d_line,
              severity = vim.diagnostic.severity.ERROR,
              source = "nuntio",
              code = "grpc-unsupported-directive",
              message = string.format("Unsupported gRPC directive '# @%s': %s", d_name, dir_reason),
            })
          end
        end
      end

      -- Unsupported directives inherited from ### Shared
      if shared_block and shared_block.metadata then
        local shared_keys = vim.tbl_keys(shared_block.metadata)
        table.sort(shared_keys)
        for _, sk in ipairs(shared_keys) do
          local ok_dir, dir_reason = Grpc.check_directive(sk)
          if not ok_dir then
            table.insert(diagnostics, {
              bufnr = bufnr,
              lnum = req_l_idx,
              end_lnum = req_l_idx,
              col = 0,
              end_col = #req_line,
              severity = vim.diagnostic.severity.ERROR,
              source = "nuntio",
              code = "grpc-unsupported-directive",
              message = string.format("Inherited directive '# @%s' from ### Shared is not supported on GRPC requests: %s", sk, dir_reason),
            })
          end
        end
      end

      -- Static metadata key/value checks (skips unresolved {{...}} values)
      for _, h in ipairs(b.headers_list or {}) do
        local h_l_idx = (h.line or b.icon_line or b.start_line) - 1
        local h_line = lines[h_l_idx + 1] or ""
        if h.name and not h.name:find("{{", 1, true) then
          local _, key_err = Grpc.validate_metadata_key(h.name)
          if key_err then
            table.insert(diagnostics, {
              bufnr = bufnr,
              lnum = h_l_idx,
              end_lnum = h_l_idx,
              col = h.col or 0,
              end_col = #h_line,
              severity = vim.diagnostic.severity.ERROR,
              source = "nuntio",
              code = "grpc-invalid-metadata",
              message = "Invalid gRPC metadata: " .. key_err,
            })
          elseif h.value and not h.value:find("{{", 1, true) then
            local _, entry_err = Grpc.validate_metadata_entry(h.name, h.value)
            if entry_err then
              table.insert(diagnostics, {
                bufnr = bufnr,
                lnum = h_l_idx,
                end_lnum = h_l_idx,
                col = h.col or 0,
                end_col = #h_line,
                severity = vim.diagnostic.severity.ERROR,
                source = "nuntio",
                code = "grpc-invalid-metadata",
                message = "Invalid gRPC metadata: " .. entry_err,
              })
            end
          end
        end
      end
    end
  end

  -- 3b. Header checks: repeated singleton headers and JSON bodies without Content-Type
  if validation_cfg.enabled ~= false and validation_cfg.headers ~= false then
    for _, b in ipairs(blocks) do
      for _, issue in ipairs(HeaderChecks.duplicate_singletons(b)) do
        local h = issue.header
        table.insert(diagnostics, {
          bufnr = bufnr,
          lnum = h.line - 1,
          end_lnum = h.line - 1,
          col = h.col or 0,
          end_col = (h.col or 0) + #h.name,
          severity = vim.diagnostic.severity.WARN,
          source = "nuntio",
          code = "duplicate-header",
          message = string.format(
            "Duplicate '%s' header (%s at line %d). It may appear only once per request.",
            h.name,
            issue.conflicting and "conflicts with the value" or "already set",
            issue.first.line
          ),
        })
      end
      if HeaderChecks.missing_json_content_type(b, blocks) then
        local l = (b.icon_line or b.start_line) - 1
        table.insert(diagnostics, {
          bufnr = bufnr,
          lnum = l,
          end_lnum = l,
          col = 0,
          end_col = #(lines[l + 1] or ""),
          severity = vim.diagnostic.severity.HINT,
          source = "nuntio",
          code = "missing-content-type",
          message = "JSON body without a Content-Type header. Add `Content-Type: application/json` (code action available).",
        })
      end
    end
  end

  -- 4. Schema-aware OpenAPI diagnostics (when a spec is active and diagnostics are enabled)
  local oa_cfg = Config.get().openapi or {}
  if oa_cfg.diagnostics ~= false then
    local oa_spec, _, oa_meta = OpenApi.get_for_buffer(bufnr)
    if oa_spec then
      for _, b in ipairs(blocks) do
        if not b.is_shared and not Grpc.is_grpc(b) and b.url and b.url ~= "" then
          local ep = OpenApiSpec.match_request(oa_spec, b.method, b.url)
          if ep then
            local issues = OpenApiSpec.validate_block(ep, b, lines)
            for _, iss in ipairs(issues) do
              table.insert(diagnostics, {
                bufnr = bufnr,
                lnum = iss.lnum,
                end_lnum = iss.lnum,
                col = iss.col,
                end_col = iss.end_col,
                severity = iss.severity,
                source = "nuntio-openapi",
                message = iss.message,
              })
            end
          end
        end
      end
    elseif oa_url_directive then
      local oa_issue = OpenApi.get_error_for_url(oa_url_directive.url)
        or (oa_meta and oa_meta.kind ~= "fetching" and oa_meta or nil)
      if oa_issue and oa_issue.message then
        table.insert(diagnostics, {
          bufnr = bufnr,
          lnum = oa_url_directive.l_idx,
          end_lnum = oa_url_directive.l_idx,
          col = oa_url_directive.col - 1,
          end_col = #oa_url_directive.line,
          severity = oa_issue.kind == "untrusted"
            and vim.diagnostic.severity.HINT
            or vim.diagnostic.severity.WARN,
          source = "nuntio-openapi",
          message = oa_issue.message,
        })
      end
    end
  end

  vim.diagnostic.set(diag_ns, bufnr, diagnostics, {})
end

--- Debounce timer table per buffer
local debounce_timers = {}

--- Setup diagnostics listeners on buffer
---@param bufnr integer
function M.setup_buffer(bufnr)
  -- Initial check
  M.check(bufnr)

  local group = vim.api.nvim_create_augroup("NuntioLspDiagnostics_" .. bufnr, { clear = true })
  vim.api.nvim_create_autocmd({ "TextChanged", "TextChangedI" }, {
    group = group,
    buffer = bufnr,
    callback = function()
      if debounce_timers[bufnr] then
        debounce_timers[bufnr]:stop()
        debounce_timers[bufnr]:close()
      end
      local timer = vim.uv.new_timer()
      debounce_timers[bufnr] = timer
      local debounce_ms = (Config.get().validation or {}).debounce_ms or 180
      timer:start(debounce_ms, 0, vim.schedule_wrap(function()
        if vim.api.nvim_buf_is_valid(bufnr) then
          M.check(bufnr)
        end
        if debounce_timers[bufnr] == timer then
          debounce_timers[bufnr] = nil
        end
      end))
    end,
  })

  vim.api.nvim_create_autocmd("BufWipeout", {
    group = group,
    buffer = bufnr,
    callback = function()
      if debounce_timers[bufnr] then
        debounce_timers[bufnr]:stop()
        debounce_timers[bufnr]:close()
        debounce_timers[bufnr] = nil
      end
    end,
  })
end

--- Clear diagnostics for buffer
---@param bufnr integer
function M.clear(bufnr)
  vim.diagnostic.reset(diag_ns, bufnr)
end

return M
