local Env = require("nuntio.env")
local Grpc = require("nuntio.grpc")
local Sensitive = require("nuntio.sensitive")
local Store = require("nuntio.store")
local Utils = require("nuntio.utils")
local Vars = require("nuntio.parser.vars")

local M = {}

local function append_errors(target, errors)
  for _, err in ipairs(errors or {}) do
    local found = false
    for _, existing in ipairs(target) do
      if err.expression and existing.expression == err.expression then
        found = true
        break
      elseif not err.expression and existing.message == err.message and existing.kind == err.kind then
        found = true
        break
      end
    end
    if not found then target[#target + 1] = err end
  end
end

local function unresolved_request_references(text)
  local refs = {}
  for expression in tostring(text or ""):gmatch("{{%s*(.-)%s*}}") do
    local name, part = expression:match("^([%w_%-]+)%.(response)%.")
    if not name then name, part = expression:match("^([%w_%-]+)%.(request)%.") end
    if name then
      refs[#refs + 1] = {
        kind = "request_reference",
        status = "unresolved",
        name = name,
        part = part,
        expression = vim.trim(expression),
        message = string.format("Unresolved request reference '%s'", name),
      }
    end
  end
  return refs
end

local function validate_interpolated_fields(url, headers, body, raw_body, metadata_entries)
  local errors = unresolved_request_references(url)
  for key, value in pairs(headers or {}) do
    append_errors(errors, unresolved_request_references(key))
    append_errors(errors, unresolved_request_references(value))
  end
  for _, entry in ipairs(metadata_entries or {}) do
    append_errors(errors, unresolved_request_references(entry.name))
    append_errors(errors, unresolved_request_references(entry.value))
  end
  if not raw_body then append_errors(errors, unresolved_request_references(body)) end
  return errors
end

--- Final pre-transport guard. Ordinary unresolved templates are allowed; only
--- request/response reference forms are rejected.
---@param resolved NuntioResolvedRequest
---@return boolean valid
---@return table[] errors
function M.validate_resolved(resolved)
  if not resolved then
    return false, { { kind = "request", status = "invalid", message = "Request resolution returned no request." } }
  end
  local errors = vim.deepcopy(resolved.validation_errors or {})
  append_errors(errors, validate_interpolated_fields(
    resolved.url,
    resolved.headers,
    resolved.validation_body or resolved.body,
    resolved.raw_body,
    resolved.metadata_entries
  ))
  return #errors == 0, errors
end

---@class NuntioResolvedRequest
---@field name? string
---@field protocol "http"|"grpc"
---@field method string
---@field url string
---@field grpc_target? { authority: string, security: "plaintext"|"tls", service: string, method: string }
---@field http_version? string
---@field headers table<string, string>
---@field metadata_entries? { name: string, value: string, is_binary?: boolean }[]
---@field secret_values? string[]
---@field body string
---@field metadata table<string, string[]>
---@field assertions string[] Interpolated `# @assert` expressions (shared block first)
---@field redirect? { file: string, overwrite: boolean }
---@field icon_line integer
---@field start_line integer
---@field end_line integer
---@field buffer_dir string
---@field raw_block NuntioBlock
---@field timeout? number Per-request timeout override in milliseconds

---@class NuntioResolveOpts
---@field env? { vars: table, default_headers: table } Pre-resolved environment (skips Env.resolve)
---@field extra_env? table Extra variables layered over the environment, e.g. { data = row }
---@field dynamic? table<string, fun():any> Extra dynamic variables, e.g. ["$iteration"]
---@field chain? NuntioChainContext Per-virtual-user responses for {{name.response...}}
---@field request_ctx? NuntioRequestContext Document-scoped semantic request index

--- Variables visible to a block, in execution precedence: document variables,
--- overridden by the `### Shared` block's, overridden by the block's own.
--- Environment variables, globals and dynamic variables are layered on top
--- of this by `Vars.interpolate`. Shared by request execution and editor
--- features (completion origin resolution) so both always agree.
---@param block NuntioBlock
---@param doc_vars? table<string, string>
---@param shared_block? NuntioBlock
---@return table<string, string>
function M.merge_variables(block, doc_vars, shared_block)
  local merged_vars = {}
  for k, v in pairs(doc_vars or {}) do
    merged_vars[k] = v
  end
  if shared_block and shared_block.variables then
    for k, v in pairs(shared_block.variables) do
      merged_vars[k] = v
    end
  end
  for k, v in pairs((block and block.variables) or {}) do
    merged_vars[k] = v
  end
  return merged_vars
end

--- Resolve an NuntioBlock into a ready-to-execute request
---@param block NuntioBlock
---@param doc_vars table<string, string>
---@param buffer_dir string
---@param bufnr? integer
---@param shared_block? NuntioBlock
---@param opts? NuntioResolveOpts
---@return NuntioResolvedRequest
function M.resolve(block, doc_vars, buffer_dir, bufnr, shared_block, opts)
  opts = opts or {}
  local env_vars, default_headers
  if opts.env then
    env_vars, default_headers = opts.env.vars, opts.env.default_headers
  else
    env_vars, default_headers = Env.resolve(buffer_dir, bufnr)
  end
  if opts.extra_env then
    env_vars = setmetatable(vim.deepcopy(opts.extra_env), { __index = env_vars })
  end
  local dynamic = opts.dynamic
  local chain = opts.chain
  local interpolation_errors = {}

  local protocol = block.protocol or (block.method and block.method:upper() == "GRPC" and "grpc") or "http"

  local merged_vars = M.merge_variables(block, doc_vars, shared_block)
  local secret_values = {}
  local secret_seen = {}
  local function track_secret(val)
    if type(val) ~= "string" then return end
    local trimmed = Utils.trim(val)
    if #trimmed >= 3 and not secret_seen[trimmed] then
      secret_seen[trimmed] = true
      secret_values[#secret_values + 1] = trimmed
    end
  end
  for k, v in pairs(merged_vars) do
    if Sensitive.is_sensitive_name(k) or Sensitive.looks_like_credential(v) then
      track_secret(v)
    end
  end
  for k, v in pairs(env_vars or {}) do
    if type(v) == "string" and (Sensitive.is_sensitive_name(k) or Sensitive.looks_like_credential(v)) then
      track_secret(v)
    end
  end
  for _, v in pairs(Store.secrets or {}) do
    track_secret(v)
  end
  for k, v in pairs(Store.globals or {}) do
    if type(v) == "string" and (Sensitive.is_sensitive_name(k) or Sensitive.looks_like_credential(v)) then
      track_secret(v)
    end
  end

  local function scrub_text(text)
    return Sensitive.redact_text(text, secret_values)
  end

  local function interpolate(text)
    local value, errors = Vars.interpolate(text, merged_vars, env_vars, dynamic, nil, chain, opts.request_ctx)
    append_errors(interpolation_errors, errors)
    return value
  end

  local extra_errors = {}

  -- Interpolate URL / gRPC target
  local resolved_url = interpolate(block.url)
  local grpc_target = nil
  local grpc_schema = nil
  if protocol == "grpc" then
    if block.http_version and block.http_version ~= "" then
      extra_errors[#extra_errors + 1] = {
        kind = "grpc",
        status = "invalid",
        line = block.icon_line,
        message = string.format(
          "HTTP version suffix '%s' is not allowed on GRPC request lines",
          block.http_version
        ),
      }
    end
    local directive_sources = {}
    if shared_block then directive_sources[#directive_sources + 1] = shared_block end
    if block then directive_sources[#directive_sources + 1] = block end
    for _, src in ipairs(directive_sources) do
      if src.metadata then
        for k, _ in pairs(src.metadata) do
          local ok, reason = Grpc.check_directive(k)
          if not ok then
            extra_errors[#extra_errors + 1] = {
              kind = "grpc_directive",
              status = "unsupported",
              line = block.icon_line,
              message = string.format("unsupported feature '# @%s': %s", k, reason),
            }
          end
        end
      end
    end

    -- Resolve optional local protobuf schema directives (`# @proto`, `# @proto-import`, `# @protoset`)
    local proto_files, import_paths, protoset_files = {}, {}, {}
    local seen_proto, seen_import, seen_protoset = {}, {}, {}
    local function resolve_schema_path(raw_val, directive_name, dest, seen)
      local val = interpolate(tostring(raw_val or ""))
      local trimmed = Utils.trim(val)
      if trimmed == "" then
        extra_errors[#extra_errors + 1] = {
          kind = "grpc_schema",
          status = "invalid",
          line = block.icon_line,
          message = string.format("# @%s requires a non-empty path", directive_name),
        }
        return
      end
      if trimmed:find("{{", 1, true) then
        return
      end
      local full = trimmed
      local norm = vim.fs.normalize(full)
      local is_abs = norm:match("^/") ~= nil or norm:match("^[A-Za-z]:[/\\]") ~= nil
      if not is_abs then
        full = vim.fs.joinpath(buffer_dir, trimmed)
      end
      full = vim.fs.normalize(full)
      if not seen[full] then
        seen[full] = true
        dest[#dest + 1] = full
      end
    end
    for _, src in ipairs(directive_sources) do
      if src.metadata then
        for _, p in ipairs(src.metadata["proto"] or {}) do
          resolve_schema_path(p, "proto", proto_files, seen_proto)
        end
        for _, p in ipairs(src.metadata["proto-import"] or {}) do
          resolve_schema_path(p, "proto-import", import_paths, seen_import)
        end
        for _, p in ipairs(src.metadata["protoset"] or {}) do
          resolve_schema_path(p, "protoset", protoset_files, seen_protoset)
        end
      end
    end
    local has_direct_import = block.metadata and block.metadata["proto-import"] and #block.metadata["proto-import"] > 0
    if has_direct_import and #proto_files == 0 then
      extra_errors[#extra_errors + 1] = {
        kind = "grpc_schema",
        status = "invalid",
        line = block.icon_line,
        message = "# @proto-import requires at least one .proto file (# @proto)",
      }
    end
    if #proto_files > 0 or #protoset_files > 0 then
      grpc_schema = {
        proto_files = proto_files,
        import_paths = #proto_files > 0 and import_paths or {},
        protoset_files = protoset_files,
      }
    end
    if resolved_url:find("{{", 1, true) then
      if #unresolved_request_references(resolved_url) == 0 then
        extra_errors[#extra_errors + 1] = {
          kind = "grpc_target",
          status = "invalid",
          line = block.icon_line,
          message = "unresolved variable in gRPC target",
        }
      end
    else
      local parsed_target, target_err = Grpc.parse_target(resolved_url)
      if target_err then
        extra_errors[#extra_errors + 1] = {
          kind = "grpc_target",
          status = "invalid",
          line = block.icon_line,
          message = scrub_text(target_err),
        }
      else
        grpc_target = parsed_target
      end
    end
  else
    -- Reject gRPC-only schema directives declared directly on an HTTP block
    if block.metadata then
      for _, k in ipairs({ "proto", "proto-import", "protoset" }) do
        if block.metadata[k] and #block.metadata[k] > 0 then
          extra_errors[#extra_errors + 1] = {
            kind = "grpc_schema",
            status = "unsupported",
            line = block.icon_line,
            message = string.format("# @%s is gRPC-only and not supported for HTTP requests", k),
          }
        end
      end
    end
    -- Escape unencoded spaces in HTTP URL for curl compatibility
    resolved_url = resolved_url:gsub(" ", "%%20")
  end

  -- Merge headers / gRPC metadata
  local resolved_headers = {}
  local metadata_entries = nil

  if protocol == "grpc" then
    local tiers = {}
    local env_tier = {}
    for k, v in pairs(default_headers or {}) do
      env_tier[#env_tier + 1] = { name = k, value = v, line = nil }
    end
    table.sort(env_tier, function(a, b) return a.name < b.name end)
    tiers[#tiers + 1] = env_tier

    if shared_block then
      local shared_tier = {}
      if shared_block.headers_list and #shared_block.headers_list > 0 then
        for _, h in ipairs(shared_block.headers_list) do
          shared_tier[#shared_tier + 1] = { name = h.name, value = h.value, line = h.line }
        end
      else
        for k, v in pairs(shared_block.headers or {}) do
          shared_tier[#shared_tier + 1] = { name = k, value = v, line = shared_block.start_line }
        end
      end
      tiers[#tiers + 1] = shared_tier
    end

    local block_tier = {}
    if block.headers_list and #block.headers_list > 0 then
      for _, h in ipairs(block.headers_list) do
        block_tier[#block_tier + 1] = { name = h.name, value = h.value, line = h.line }
      end
    else
      for k, v in pairs(block.headers or {}) do
        block_tier[#block_tier + 1] = { name = k, value = v, line = block.icon_line }
      end
    end
    tiers[#tiers + 1] = block_tier

    local merged_list = {}
    for _, tier in ipairs(tiers) do
      local tier_resolved = {}
      local tier_keys = {}
      for _, h in ipairs(tier) do
        local hk = interpolate(h.name)
        local hv = interpolate(h.value)
        local lk = Utils.trim(hk):lower()
        tier_keys[lk] = true
        tier_resolved[#tier_resolved + 1] = { name = hk, value = hv, line = h.line }
      end
      if next(tier_keys) ~= nil then
        local kept = {}
        for _, existing in ipairs(merged_list) do
          if not tier_keys[Utils.trim(existing.name):lower()] then
            kept[#kept + 1] = existing
          end
        end
        for _, item in ipairs(tier_resolved) do
          kept[#kept + 1] = item
        end
        merged_list = kept
      end
    end

    metadata_entries = {}
    for _, h in ipairs(merged_list) do
      if Sensitive.is_sensitive_name(h.name) or Sensitive.looks_like_credential(h.value) then
        track_secret(h.value)
      end
      local entry, err = Grpc.validate_metadata_entry(h.name, h.value)
      if err then
        extra_errors[#extra_errors + 1] = {
          kind = "grpc_metadata",
          status = "invalid",
          line = h.line or block.icon_line,
          message = scrub_text(err),
        }
      else
        metadata_entries[#metadata_entries + 1] = entry
        resolved_headers[entry.name] = entry.value
      end
    end
  else
    -- Merge HTTP headers case-insensitively: default_headers -> shared_headers -> block_headers
    local raw_headers = {}
    local header_case_map = {} -- lowercase -> original key

    local function add_headers(src)
      for k, v in pairs(src or {}) do
        local lk = k:lower()
        local prev_key = header_case_map[lk]
        if prev_key and prev_key ~= k then
          raw_headers[prev_key] = nil
        end
        header_case_map[lk] = k
        raw_headers[k] = v
      end
    end

    add_headers(default_headers)
    if shared_block and shared_block.headers then
      add_headers(shared_block.headers)
    end
    add_headers(block.headers)

    for k, v in pairs(raw_headers) do
      local hk = interpolate(k)
      local hv = interpolate(v)
      resolved_headers[hk] = hv
    end
  end

  -- Resolve body
  local body_text = block.body or ""
  local is_binary_file = false
  local raw_body = false
  local raw_body_segments = {}

  if block.body_file and block.body_file ~= "" then
    local target_path = block.body_file
    local is_raw = false
    if target_path:sub(1, 1) == "@" then
      is_raw = true
      raw_body = true
      target_path = Utils.trim(target_path:sub(2))
    end
    if not vim.fs.normalize(target_path):match("^/") then
      target_path = vim.fs.joinpath(buffer_dir, target_path)
    end

    local file_content = Utils.read_file(target_path)
    if file_content then
      if is_raw then
        body_text = file_content
        is_binary_file = true
      else
        body_text = interpolate(file_content)
      end
    else
      if protocol == "grpc" then
        extra_errors[#extra_errors + 1] = {
          kind = "grpc_body_file",
          status = "invalid",
          line = block.icon_line,
          message = "could not read gRPC body file: " .. target_path,
        }
      else
        vim.notify("nuntio: could not read body file: " .. target_path, vim.log.levels.WARN)
      end
    end

    -- Infer Content-Type from file extension if not explicitly set (HTTP only)
    if protocol == "http" and not resolved_headers["Content-Type"] and not resolved_headers["content-type"] then
      local ext = target_path:match("%.([%w]+)$")
      if ext then
        ext = ext:lower()
        local mime_types = {
          json = "application/json",
          xml = "application/xml",
          html = "text/html",
          txt = "text/plain",
          png = "image/png",
          jpg = "image/jpeg",
          jpeg = "image/jpeg",
          pdf = "application/pdf",
          zip = "application/zip",
          csv = "text/csv",
        }
        if mime_types[ext] then
          resolved_headers["Content-Type"] = mime_types[ext]
        end
      end
    end
  else
    -- Resolve embedded file inclusions in multipart/form-data or multiline bodies: lines starting with "< " or "<@ "
    if body_text:find("\n<") or body_text:find("^<") then
      local lines = Utils.split_lines(body_text)
      local new_lines = {}
      for _, l in ipairs(lines) do
        local is_raw_inc, inc_path = l:match("^<(@?)%s*(.-)$")
        if inc_path and inc_path ~= "" and not inc_path:match("^%s*{%%") then
          local full_inc = inc_path
          if not vim.fs.normalize(full_inc):match("^/") then
            full_inc = vim.fs.joinpath(buffer_dir, full_inc)
          end
          local inc_content = Utils.read_file(full_inc)
          if inc_content then
            if is_raw_inc ~= "@" then
              inc_content = interpolate(inc_content)
            else
              local marker = "\0NUNTIO_RAW_" .. tostring(#raw_body_segments + 1) .. "\0"
              raw_body_segments[#raw_body_segments + 1] = { marker = marker, content = inc_content }
              inc_content = marker
            end
            table.insert(new_lines, inc_content)
          else
            table.insert(new_lines, l)
          end
        else
          table.insert(new_lines, l)
        end
      end
      body_text = table.concat(new_lines, "\n")
    end

    if not is_binary_file then
      body_text = interpolate(body_text)
    end
  end

  local validation_body = body_text
  local resolved_body = body_text
  for _, segment in ipairs(raw_body_segments) do
    resolved_body = resolved_body:gsub(segment.marker, function() return segment.content end)
  end
  local validation_errors = vim.deepcopy(interpolation_errors)
  append_errors(validation_errors, extra_errors)
  append_errors(validation_errors, validate_interpolated_fields(
    resolved_url,
    resolved_headers,
    validation_body,
    raw_body,
    metadata_entries
  ))

  if protocol == "grpc" then
    local trimmed_body = Utils.trim(resolved_body)
    if trimmed_body == "" then
      resolved_body = "{}"
    elseif not trimmed_body:find("{{", 1, true) then
      local ok, decode_err = pcall(vim.json.decode, trimmed_body)
      if not ok then
        append_errors(validation_errors, {
          {
            kind = "grpc_body",
            status = "invalid",
            line = block.icon_line,
            message = "malformed JSON in gRPC request body: " .. scrub_text(tostring(decode_err)),
          },
        })
      end
    end
  else
    -- Auto-infer Content-Type if missing and body exists (HTTP only)
    local has_content_type = false
    for k, _ in pairs(resolved_headers) do
      if k:lower() == "content-type" then
        has_content_type = true
        break
      end
    end

    if not has_content_type and resolved_body ~= "" then
      local trimmed_body = Utils.trim(resolved_body)
      if (trimmed_body:sub(1, 1) == "{" and trimmed_body:sub(-1) == "}") or
         (trimmed_body:sub(1, 1) == "[" and trimmed_body:sub(-1) == "]") then
        resolved_headers["Content-Type"] = "application/json"
      elseif trimmed_body:find("=") and not trimmed_body:find("\n") then
        resolved_headers["Content-Type"] = "application/x-www-form-urlencoded"
      end
    end
  end

  -- Interpolate assertions: ### Shared asserts apply to every request
  local assertions = {}
  local assert_sources = {
    shared_block and shared_block.metadata and shared_block.metadata["assert"] or {},
    block.metadata and block.metadata["assert"] or {},
  }
  for _, list in ipairs(assert_sources) do
    for _, expr in ipairs(list) do
      table.insert(assertions, interpolate(expr))
    end
  end

  return {
    name = block.name,
    protocol = protocol,
    method = block.method:upper(),
    url = resolved_url,
    grpc_target = grpc_target,
    grpc_schema = grpc_schema,
    http_version = block.http_version,
    headers = resolved_headers,
    metadata_entries = metadata_entries,
    secret_values = secret_values,
    body = resolved_body,
    validation_body = validation_body,
    raw_body = raw_body,
    validation_errors = validation_errors,
    metadata = block.metadata or {},
    assertions = assertions,
    redirect = block.redirect,
    icon_line = block.icon_line,
    start_line = block.start_line,
    end_line = block.end_line,
    buffer_dir = buffer_dir,
    raw_block = block,
  }
end

return M
