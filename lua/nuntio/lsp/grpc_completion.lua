local Config = require("nuntio.config")
local Document = require("nuntio.parser.document")
local Env = require("nuntio.env")
local Grpc = require("nuntio.grpc")
local Native = require("nuntio.transport.native")
local ResponseCompletion = require("nuntio.lsp.response_completion")
local Sensitive = require("nuntio.sensitive")
local Sources = require("nuntio.lsp.sources")
local Store = require("nuntio.store")
local Utils = require("nuntio.utils")
local Vars = require("nuntio.parser.vars")

local M = {}

local DEFAULT_TTL_MS = 60000
local ERROR_TTL_MS = 15000
local DEFAULT_TIMEOUT_MS = 5000

local EPHEMERAL_TRACING_KEYS = {
  ["x-request-id"] = true,
  ["request-id"] = true,
  ["x-correlation-id"] = true,
  ["correlation-id"] = true,
  ["x-trace-id"] = true,
  ["traceparent"] = true,
  ["tracestate"] = true,
  ["b3"] = true,
  ["x-b3-traceid"] = true,
  ["x-b3-spanid"] = true,
  ["x-b3-parentspanid"] = true,
  ["x-b3-sampled"] = true,
  ["x-b3-flags"] = true,
  ["x-amzn-trace-id"] = true,
  ["x-cloud-trace-context"] = true,
  ["x-ot-span-context"] = true,
  ["grpc-trace-bin"] = true,
}

-- Per-session random salt so cache keys never expose raw credentials in memory dumps/debug output.
local session_salt = tostring(vim.uv.hrtime()) .. "-" .. tostring(math.random(100000, 999999))

---@type table<string, { schema: table, fetched_at_ms: integer, source_label: string, file_stamp?: string }>
local schema_cache = {}
---@type table<string, { message: string, failed_at_ms: integer }>
local error_cache = {}
---@type table<string, { job: any, callbacks: fun(schema: table|nil, err: string|nil)[] }>
local in_flight = {}
---@type table<string, boolean>
local session_trusted = {}

local function now_ms()
  return math.floor(vim.uv.hrtime() / 1000000)
end

local function grpc_lsp_cfg()
  local cfg = Config.get()
  local grpc = type(cfg.grpc) == "table" and cfg.grpc or {}
  local refl = type(grpc.lsp_reflection) == "table" and grpc.lsp_reflection or {}
  return {
    enabled = refl.enabled ~= false,
    trust_localhost = refl.trust_localhost ~= false,
    auto_reflect_remote = refl.auto_reflect_remote == true,
    ttl_ms = tonumber(refl.ttl_ms) or DEFAULT_TTL_MS,
    timeout_ms = tonumber(refl.timeout_ms) or DEFAULT_TIMEOUT_MS,
  }
end

local function endpoint_trust_key(authority, security)
  return tostring(security or "plaintext") .. "|" .. tostring(authority or ""):lower()
end

--- Check whether an authority points to loopback (localhost / 127.0.0.1 / [::1]).
---@param authority string
---@return boolean
function M.is_localhost_authority(authority)
  if type(authority) ~= "string" or authority == "" then return false end
  local lower = authority:lower()
  if lower:match("^localhost:%d+$") or lower == "localhost" then return true end
  if lower:match("^127%.%d+%.%d+%.%d+:%d+$") or lower:match("^127%.%d+%.%d+%.%d+$") then return true end
  if lower:match("^%[::1%]:%d+$") or lower == "[::1]" then return true end
  return false
end

--- Check whether a remote gRPC endpoint is trusted for background LSP reflection.
---@param authority string
---@param security string
---@return boolean
function M.is_trusted_endpoint(authority, security)
  local key = endpoint_trust_key(authority, security)
  if session_trusted[key] then
    return true
  end
  local cfg = grpc_lsp_cfg()
  if cfg.auto_reflect_remote then
    return true
  end
  if cfg.trust_localhost and M.is_localhost_authority(authority) then
    return true
  end
  return false
end

--- Trust a gRPC endpoint for the current Neovim session.
---@param authority string
---@param security? string
function M.trust_endpoint(authority, security)
  if type(authority) ~= "string" or authority == "" then return end
  local key = endpoint_trust_key(authority, security or "plaintext")
  session_trusted[key] = true
  -- Clear any negative cache entries for this authority so the next completion reflects immediately
  for k, _ in pairs(error_cache) do
    if k:find(key, 1, true) then
      error_cache[k] = nil
    end
  end
end

--- Clear all cached gRPC schemas, error entries, active jobs, and session trusts.
function M.clear()
  for _, entry in pairs(in_flight) do
    if entry.job and entry.job.kill then
      pcall(function() entry.job:kill("sigterm") end)
    end
  end
  schema_cache = {}
  error_cache = {}
  in_flight = {}
  session_trusted = {}
end

--- Inject a pre-parsed IntrospectSchema into the in-memory cache (also useful for testing).
---@param cache_key string
---@param schema table
---@param source_label? string
---@param file_stamp? string
function M.set_cached_schema(cache_key, schema, source_label, file_stamp)
  schema_cache[cache_key] = {
    schema = schema,
    fetched_at_ms = now_ms(),
    source_label = source_label or (schema and schema.source) or "reflection",
    file_stamp = file_stamp,
  }
  error_cache[cache_key] = nil
end

--- Compute a lightweight file mtime+size stamp for local `.proto` / `.protoset` files.
---@param schema_cfg table
---@return string
local function compute_local_file_stamp(schema_cfg)
  local parts = {}
  local function stamp_list(tag, list)
    for _, p in ipairs(list or {}) do
      local st = vim.uv.fs_stat(p)
      if st then
        local mtime = st.mtime and (tostring(st.mtime.sec) .. "." .. tostring(st.mtime.nsec or 0)) or "0"
        parts[#parts + 1] = tag .. ":" .. p .. ":" .. tostring(st.size or 0) .. ":" .. mtime
      else
        parts[#parts + 1] = tag .. ":" .. p .. ":missing"
      end
    end
  end
  stamp_list("p", schema_cfg.proto_files)
  stamp_list("i", schema_cfg.import_paths)
  stamp_list("b", schema_cfg.protoset_files)
  return table.concat(parts, "|")
end

--- Compute an opaque keyed hash of reflection-relevant metadata so secrets never appear in cache keys.
---@param metadata { name: string, value: string }[]
---@return string
local function compute_auth_context_hash(metadata)
  local items = {}
  for _, entry in ipairs(metadata or {}) do
    local k = tostring(entry.name or ""):lower()
    local v = tostring(entry.value or "")
    if k ~= "" and (not EPHEMERAL_TRACING_KEYS[k] or Sensitive.looks_like_credential(v)) then
      items[#items + 1] = k .. "=" .. v
    end
  end
  table.sort(items)
  return vim.fn.sha256(session_salt .. "|" .. table.concat(items, "\n"))
end

--- Parse a possibly partial gRPC target string into endpoint + typed service/method segments.
---@param raw string
---@return { authority: string, security: string, scheme_prefix: string, raw_authority: string, has_service_slash: boolean, service: string, has_method_slash: boolean, method: string }|nil
function M.parse_partial_target(raw)
  if type(raw) ~= "string" then return nil end
  local trimmed = Utils.trim(raw)
  if trimmed == "" or trimmed:find("[?#%s]") then return nil end

  local security = "plaintext"
  local default_port = nil
  local scheme_prefix = ""
  local rest = trimmed

  local scheme, after = trimmed:match("^([%a][%w%+%-%.]*)://(.*)$")
  if scheme then
    local low = scheme:lower()
    if low == "grpc" then
      security = "plaintext"
      default_port = 80
      scheme_prefix = scheme .. "://"
      rest = after
    elseif low == "grpcs" then
      security = "tls"
      default_port = 443
      scheme_prefix = scheme .. "://"
      rest = after
    else
      return nil
    end
  end

  if rest == "" or rest:sub(1, 1) == "/" then return nil end

  local slash1 = rest:find("/", 1, true)
  local raw_authority = slash1 and rest:sub(1, slash1 - 1) or rest
  if raw_authority == "" or raw_authority:find("@", 1, true) then return nil end

  -- Normalize authority via Grpc.parse_target using a dummy service/method so validation is 100% consistent
  local probe = scheme_prefix .. raw_authority .. "/nuntio.Probe/Ping"
  local parsed_probe = Grpc.parse_target(probe)
  if not parsed_probe then return nil end

  local after_auth = slash1 and rest:sub(slash1 + 1) or ""
  local slash2 = slash1 and after_auth:find("/", 1, true) or nil
  local service = slash2 and after_auth:sub(1, slash2 - 1) or after_auth
  local method = slash2 and after_auth:sub(slash2 + 1) or ""

  return {
    authority = parsed_probe.authority,
    security = parsed_probe.security,
    scheme_prefix = scheme_prefix,
    raw_authority = raw_authority,
    has_service_slash = slash1 ~= nil,
    service = service,
    has_method_slash = slash2 ~= nil,
    method = method,
  }
end

--- Build the cache key and introspection payload for a GRPC block.
---@param bufnr integer
---@param lines string[]
---@param lnum integer 0-based
---@return table|nil ctx
function M.resolve_block_context(bufnr, lines, lnum)
  local blocks, doc_vars = Document.parse_document(lines)
  local shared_block = Document.find_shared_block(blocks)
  local target_block = nil
  local line1 = lnum + 1
  for _, b in ipairs(blocks) do
    if not b.is_shared and line1 >= b.start_line and line1 <= b.end_line then
      target_block = b
      break
    end
  end
  if not target_block or not Grpc.is_grpc(target_block) then
    return nil
  end

  local buf_name = vim.api.nvim_buf_get_name(bufnr)
  local buffer_dir = (buf_name and buf_name ~= "") and vim.fs.dirname(buf_name) or vim.uv.cwd()
  local env_vars, default_headers = Env.resolve(buffer_dir, bufnr)

  local merged_vars = {}
  for k, v in pairs(doc_vars or {}) do merged_vars[k] = v end
  if shared_block and shared_block.variables then
    for k, v in pairs(shared_block.variables) do merged_vars[k] = v end
  end
  for k, v in pairs(target_block.variables or {}) do merged_vars[k] = v end

  local function interp(text)
    if type(text) ~= "string" or not text:find("{{", 1, true) then
      return text or ""
    end
    local val = Vars.interpolate(text, merged_vars, env_vars, nil, nil, nil, { bufnr = bufnr })
    return val or text
  end

  -- Collect local `# @proto`, `# @proto-import`, `# @protoset` from Shared + block
  local proto_files, import_paths, protoset_files = {}, {}, {}
  local seen_p, seen_i, seen_b = {}, {}, {}
  local function add_path(raw_val, dest, seen)
    local t = Utils.trim(interp(tostring(raw_val or "")))
    if t == "" or t:find("{{", 1, true) then return end
    local norm = vim.fs.normalize(t)
    local is_abs = norm:match("^/") ~= nil or norm:match("^[A-Za-z]:[/\\]") ~= nil
    local full = is_abs and norm or vim.fs.normalize(vim.fs.joinpath(buffer_dir, t))
    if not seen[full] then
      seen[full] = true
      dest[#dest + 1] = full
    end
  end
  local dir_sources = {}
  if shared_block then dir_sources[#dir_sources + 1] = shared_block end
  dir_sources[#dir_sources + 1] = target_block
  for _, src in ipairs(dir_sources) do
    if src.metadata then
      for _, p in ipairs(src.metadata["proto"] or {}) do add_path(p, proto_files, seen_p) end
      for _, p in ipairs(src.metadata["proto-import"] or {}) do add_path(p, import_paths, seen_i) end
      for _, p in ipairs(src.metadata["protoset"] or {}) do add_path(p, protoset_files, seen_b) end
    end
  end
  local local_schema = nil
  if #proto_files > 0 or #protoset_files > 0 then
    local_schema = {
      proto_files = proto_files,
      import_paths = #proto_files > 0 and import_paths or {},
      protoset_files = protoset_files,
    }
  end

  -- Resolve target URL/endpoint
  local resolved_url = interp(target_block.url or "")
  local parsed_partial = nil
  if not resolved_url:find("{{", 1, true) then
    parsed_partial = M.parse_partial_target(resolved_url)
  end

  -- Collect auth/reflection metadata (from env defaults + Shared + block) without exposing secrets
  local metadata = {}
  local function append_valid_metadata(raw_name, raw_val)
    local iv = interp(tostring(raw_val or ""))
    if iv:find("{{", 1, true) then return end
    local entry = Grpc.validate_metadata_entry(tostring(raw_name or ""), iv)
    if entry then
      metadata[#metadata + 1] = { name = entry.name, value = entry.value }
    end
  end
  for k, v in pairs(default_headers or {}) do
    append_valid_metadata(k, v)
  end
  for _, src in ipairs(dir_sources) do
    for _, h in ipairs(src.headers_list or {}) do
      append_valid_metadata(h.name, h.value)
    end
  end

  local cache_key = nil
  local file_stamp = nil
  if local_schema then
    file_stamp = compute_local_file_stamp(local_schema)
    cache_key = "local|" .. vim.fn.sha256(
      table.concat(local_schema.proto_files, ",")
        .. ";" .. table.concat(local_schema.import_paths, ",")
        .. ";" .. table.concat(local_schema.protoset_files, ",")
    )
  elseif parsed_partial then
    local auth_hash = compute_auth_context_hash(metadata)
    cache_key = "refl|" .. endpoint_trust_key(parsed_partial.authority, parsed_partial.security) .. "|" .. auth_hash
  end

  return {
    block = target_block,
    shared_block = shared_block,
    buffer_dir = buffer_dir,
    resolved_url = resolved_url,
    parsed_partial = parsed_partial,
    local_schema = local_schema,
    metadata = metadata,
    cache_key = cache_key,
    file_stamp = file_stamp,
    interp = interp,
  }
end

--- Trigger an asynchronous `nuntio grpc introspect --stdio` call (coalescing concurrent callers).
---@param ctx table
---@param opts? { force?: boolean, on_done?: fun(schema: table|nil, err: string|nil) }
---@return table|nil schema, string|nil status
function M.get_or_fetch(ctx, opts)
  opts = opts or {}
  if not ctx or not ctx.cache_key then
    return nil, "no_target"
  end
  local cfg = grpc_lsp_cfg()
  if not cfg.enabled and not opts.force then
    return nil, "disabled"
  end

  local key = ctx.cache_key
  local now = now_ms()

  -- 1. Check fresh cache hit (local schemas auto-invalidate on file stamp change; reflection uses TTL)
  if not opts.force then
    local cached = schema_cache[key]
    if cached then
      if ctx.local_schema then
        if cached.file_stamp == ctx.file_stamp then
          if opts.on_done then opts.on_done(cached.schema, nil) end
          return cached.schema, "cached"
        end
      elseif (now - cached.fetched_at_ms) < cfg.ttl_ms then
        if opts.on_done then opts.on_done(cached.schema, nil) end
        return cached.schema, "cached"
      end
    end

    local failed = error_cache[key]
    if failed and (now - failed.failed_at_ms) < ERROR_TTL_MS then
      if opts.on_done then opts.on_done(nil, failed.message) end
      return nil, "error"
    end
  end

  -- 2. Enforce trust boundary for remote reflection (local .proto/protoset is always allowed offline)
  if not ctx.local_schema then
    local pp = ctx.parsed_partial
    if not pp then
      return nil, "no_target"
    end
    if opts.force then
      M.trust_endpoint(pp.authority, pp.security)
    elseif not M.is_trusted_endpoint(pp.authority, pp.security) then
      if opts.on_done then opts.on_done(nil, "untrusted remote endpoint") end
      return nil, "untrusted"
    end
  end

  -- 3. Deduplicate in-flight requests
  if in_flight[key] then
    if opts.on_done then
      table.insert(in_flight[key].callbacks, opts.on_done)
    end
    return nil, "loading"
  end

  local bin = Native.resolve_binary()
  if vim.fn.executable(bin) ~= 1 then
    if opts.on_done then opts.on_done(nil, "native nuntio binary not found: " .. tostring(bin)) end
    return nil, "no_binary"
  end

  local payload = {
    timeout_ms = cfg.timeout_ms,
  }
  local source_label
  if ctx.local_schema then
    payload.schema = {
      proto_files = ctx.local_schema.proto_files,
      import_paths = ctx.local_schema.import_paths,
      protoset_files = ctx.local_schema.protoset_files,
    }
    source_label = "local schema"
  else
    local pp = ctx.parsed_partial
    payload.target = (pp.security == "tls" and "grpcs://" or "grpc://") .. pp.authority
    payload.metadata = ctx.metadata
    source_label = "reflection (" .. pp.authority .. ")"
  end

  local ok_enc, stdin_json = pcall(vim.json.encode, payload)
  if not ok_enc or type(stdin_json) ~= "string" then
    if opts.on_done then opts.on_done(nil, "failed encoding introspect request") end
    return nil, "error"
  end

  local callbacks = {}
  if opts.on_done then callbacks[1] = opts.on_done end
  local entry = { job = nil, callbacks = callbacks }
  in_flight[key] = entry

  local ok_spawn, job = pcall(vim.system, { bin, "grpc", "introspect", "--stdio" }, {
    stdin = stdin_json,
    text = true,
  }, function(result)
    vim.schedule(function()
      if in_flight[key] ~= entry then
        -- Cleared while in-flight
        return
      end
      in_flight[key] = nil

      local parsed_schema = nil
      local err_msg = nil
      if result and result.code == 0 and type(result.stdout) == "string" and result.stdout ~= "" then
        local ok_dec, decoded = pcall(vim.json.decode, result.stdout)
        if ok_dec and type(decoded) == "table" and type(decoded.services) == "table" then
          parsed_schema = decoded
          schema_cache[key] = {
            schema = decoded,
            fetched_at_ms = now_ms(),
            source_label = source_label,
            file_stamp = ctx.file_stamp,
          }
          error_cache[key] = nil
        else
          err_msg = "invalid JSON returned by `nuntio grpc introspect`"
        end
      else
        local stderr = Utils.trim((result and result.stderr) or "")
        err_msg = stderr ~= "" and stderr or ("introspect exited with code " .. tostring(result and result.code or -1))
      end

      if err_msg then
        error_cache[key] = {
          message = err_msg,
          failed_at_ms = now_ms(),
        }
      end

      for _, cb in ipairs(entry.callbacks) do
        pcall(cb, parsed_schema, err_msg)
      end
    end)
  end)

  if not ok_spawn then
    in_flight[key] = nil
    if opts.on_done then opts.on_done(nil, tostring(job)) end
    return nil, "error"
  end
  entry.job = job
  return nil, "loading"
end

local function make_edit_item(label, kind, detail, doc, new_text, lnum, start_col, end_col, sort_text)
  local item = {
    label = label,
    kind = kind,
    detail = detail or "",
    filterText = label,
    sortText = sort_text,
    insertTextFormat = 1,
    textEdit = {
      newText = new_text,
      range = {
        start = { line = lnum, character = start_col },
        ["end"] = { line = lnum, character = end_col },
      },
    },
  }
  if doc and doc ~= "" then
    item.documentation = { kind = "markdown", value = doc }
  end
  return item
end

local function method_mode_label(m)
  if m.client_streaming and m.server_streaming then return "Bidi-streaming" end
  if m.server_streaming then return "Server-streaming" end
  if m.client_streaming then return "Client-streaming" end
  return "Unary"
end

local function short_type(full_name)
  if type(full_name) ~= "string" then return "" end
  return full_name:match("([^%.]+)$") or full_name
end

local function describe_field_type(field)
  if field.is_map then
    local val_t = field.map_value_type and short_type(field.map_value_type) or (field.map_value_kind or "any")
    return string.format("map<%s, %s>", field.map_key_kind or "string", val_t)
  end
  local base
  if field.wkt then
    base = field.type_name or field.kind
  elseif field.kind == "message" or field.kind == "enum" then
    base = short_type(field.type_name or field.kind)
  elseif field.kind == "int64" or field.kind == "uint64" or field.kind == "sint64"
    or field.kind == "fixed64" or field.kind == "sfixed64" then
    base = field.kind .. " (JSON string)"
  elseif field.kind == "bytes" then
    base = "bytes (base64)"
  else
    base = field.kind or "any"
  end
  if field.repeated then
    base = "repeated " .. base
  end
  if field.oneof then
    base = base .. " [oneof " .. field.oneof .. "]"
  end
  return base
end

local function example_value_for_field(field, schema)
  if field.is_map then return "{}" end
  if field.repeated then return "[]" end
  if field.wkt == "timestamp" then return '"2026-01-01T00:00:00Z"' end
  if field.wkt == "duration" then return '"1s"' end
  if field.wkt == "field_mask" then return '""' end
  if field.wkt == "any" then return '{"@type": "type.googleapis.com/"}' end
  if field.wkt == "struct" or field.wkt == "empty" then return "{}" end
  if field.wkt == "list_value" then return "[]" end
  if field.wkt == "value" then return "null" end
  if field.wkt == "wrapper" then
    local tn = field.type_name or ""
    if tn:find("BoolValue", 1, true) then return "false" end
    if tn:find("Int64", 1, true) or tn:find("UInt64", 1, true) then return '"0"' end
    if tn:find("Int32", 1, true) or tn:find("UInt32", 1, true)
      or tn:find("Float", 1, true) or tn:find("Double", 1, true) then return "0" end
    return '""'
  end
  if field.kind == "string" or field.kind == "bytes" then return '""' end
  if field.kind == "bool" then return "false" end
  if field.kind == "int64" or field.kind == "uint64" or field.kind == "sint64"
    or field.kind == "fixed64" or field.kind == "sfixed64" then
    return '"0"'
  end
  if field.kind == "int32" or field.kind == "uint32" or field.kind == "sint32"
    or field.kind == "fixed32" or field.kind == "sfixed32"
    or field.kind == "float" or field.kind == "double" then
    return "0"
  end
  if field.kind == "enum" then
    local en = schema and schema.enums and schema.enums[field.type_name]
    if en and type(en.values) == "table" and en.values[1] then
      return '"' .. en.values[1] .. '"'
    end
    return '""'
  end
  if field.kind == "message" then return "{}" end
  return "null"
end

local function format_message_fields_doc(schema, msg_name, max_fields)
  local msg = schema and schema.messages and schema.messages[msg_name]
  if not msg or type(msg.fields) ~= "table" or #msg.fields == 0 then
    return "_(empty message)_"
  end
  local out = {}
  local limit = max_fields or 12
  for i, f in ipairs(msg.fields) do
    if i > limit then
      out[#out + 1] = string.format("- _… and %d more field(s)_", #msg.fields - limit)
      break
    end
    out[#out + 1] = string.format("- `%s`: `%s`", f.json_name or f.name, describe_field_type(f))
  end
  return table.concat(out, "\n")
end

--- Find a service and optional method inside an IntrospectSchema.
local function find_service_and_method(schema, service_name, method_name)
  if type(schema) ~= "table" or type(schema.services) ~= "table" then return nil, nil end
  for _, svc in ipairs(schema.services) do
    if svc.full_name == service_name then
      if not method_name or method_name == "" then
        return svc, nil
      end
      for _, m in ipairs(svc.methods or {}) do
        if m.name == method_name then
          return svc, m
        end
      end
      return svc, nil
    end
  end
  return nil, nil
end

--- Provide service and method completions on a `GRPC <target>` request line.
---@param bufnr integer
---@param lines string[]
---@param lnum integer 0-based
---@param col integer 0-based UTF-8 byte column
---@return { isIncomplete: boolean, items: table[] }|nil
function M.complete_target(bufnr, lines, lnum, col)
  local line = lines[lnum + 1] or ""
  local prefix = line:sub(1, col)
  local lead, rest_prefix = prefix:match("^(%s*[Gg][Rr][Pp][Cc]%s+)(.*)$")
  if not lead then return nil end

  -- Locate the authority/service/method slash structure in the prefix after `GRPC `
  local scheme_part, after_scheme = rest_prefix:match("^([%a][%w%+%-%.]*://)(.*)$")
  local search_base = scheme_part and after_scheme or rest_prefix
  local base_offset = #lead + (scheme_part and #scheme_part or 0)

  local slash1 = search_base:find("/", 1, true)
  if not slash1 then
    -- Cursor is still typing the authority/host; don't interfere with variable/host editing
    return nil
  end

  local ctx = M.resolve_block_context(bufnr, lines, lnum)
  if not ctx then return nil end

  local schema, status = M.get_or_fetch(ctx)
  if not schema then
    if status == "loading" then
      return { isIncomplete = true, items = {} }
    end
    return nil
  end

  local after_auth = search_base:sub(slash1 + 1)
  local slash2 = after_auth:find("/", 1, true)
  local src_tag = schema.source == "local" and "local schema" or "reflection"
  local items = {}

  if not slash2 then
    -- Completing SERVICE name after `<authority>/`
    local start_col = base_offset + slash1
    local end_col = ResponseCompletion.token_end(line, col, "[^/%s]")
    local has_trailing_slash = line:sub(end_col + 1, end_col + 1) == "/"
    local typed = after_auth:lower()

    for idx, svc in ipairs(schema.services or {}) do
      if typed == "" or svc.full_name:lower():find(typed, 1, true) then
        local method_lines = {}
        for _, m in ipairs(svc.methods or {}) do
          method_lines[#method_lines + 1] = string.format(
            "- `%s` (%s: `%s` → `%s`)",
            m.name,
            method_mode_label(m),
            short_type(m.input_type),
            short_type(m.output_type)
          )
        end
        local detail = string.format("gRPC Service (%d methods · %s)", #(svc.methods or {}), src_tag)
        local doc = string.format("### `%s`\n\n%s", svc.full_name, table.concat(method_lines, "\n"))
        local new_text = has_trailing_slash and svc.full_name or (svc.full_name .. "/")
        items[#items + 1] = make_edit_item(
          svc.full_name,
          Sources.kinds.Module or Sources.kinds.Reference,
          detail,
          doc,
          new_text,
          lnum,
          start_col,
          end_col,
          string.format("%04d", idx)
        )
      end
    end
    return { isIncomplete = false, items = items }
  else
    -- Completing METHOD name after `<authority>/<service>/`
    local raw_service = after_auth:sub(1, slash2 - 1)
    local resolved_service = ctx.interp and ctx.interp(raw_service) or raw_service
    local svc = find_service_and_method(schema, resolved_service, nil)
    if not svc then return nil end

    local start_col = base_offset + slash1 + slash2
    local end_col = ResponseCompletion.token_end(line, col, "[^/%s]")
    local typed = after_auth:sub(slash2 + 1):lower()

    for idx, m in ipairs(svc.methods or {}) do
      if typed == "" or m.name:lower():find(typed, 1, true) then
        local is_unary = not m.client_streaming and not m.server_streaming
        local mode_lbl = method_mode_label(m)
        local detail = string.format(
          "(%s) %s -> %s",
          mode_lbl,
          short_type(m.input_type),
          short_type(m.output_type)
        )
        local doc = table.concat({
          string.format("### `%s/%s`", svc.full_name, m.name),
          "",
          string.format("**Mode**: %s · **Source**: %s", mode_lbl, src_tag),
          "",
          string.format("**Request (`%s`)**:", m.input_type),
          format_message_fields_doc(schema, m.input_type, 10),
          "",
          string.format("**Response (`%s`)**:", m.output_type),
          format_message_fields_doc(schema, m.output_type, 10),
        }, "\n")
        local sort_prefix = is_unary and "0" or "1"
        items[#items + 1] = make_edit_item(
          m.name,
          Sources.kinds.Method or Sources.kinds.Function or Sources.kinds.Reference,
          detail,
          doc,
          m.name,
          lnum,
          start_col,
          end_col,
          sort_prefix .. string.format("%04d", idx)
        )
      end
    end
    return { isIncomplete = false, items = items }
  end
end

--- Walk JSON body text up to the cursor to recover:
--- 1. The nested object field path (e.g. `{ "detail" }` when inside `"detail": { <cursor> }`),
--- 2. Existing keys already declared at the current object nesting level,
--- 3. Whether the cursor is inside an array of a specific field (e.g. `"levels": [ "<cursor>`).
---@param text string
---@return { path: string[], existing_keys: table<string, boolean>, active_array_field: string|nil }
function M.scan_json_body_context(text)
  local stack = {} -- each frame: { kind = "object"|"array", pending_key = string|nil, keys = {} }
  local i = 1
  local n = #text
  local in_str = false
  local escaped = false
  local str_start = nil
  local last_string = nil

  while i <= n do
    local ch = text:sub(i, i)
    if in_str then
      if escaped then
        escaped = false
      elseif ch == "\\" then
        escaped = true
      elseif ch == '"' then
        in_str = false
        last_string = text:sub(str_start + 1, i - 1)
      end
    else
      if ch == '"' then
        in_str = true
        str_start = i
      elseif ch == ":" then
        local top = stack[#stack]
        if top and top.kind == "object" and last_string ~= nil then
          top.pending_key = last_string
          top.keys[last_string] = true
          last_string = nil
        end
      elseif ch == "{" then
        local top = stack[#stack]
        local field_name = nil
        if top then
          if top.kind == "object" then
            field_name = top.pending_key
          elseif top.kind == "array" then
            field_name = top.field_name
          end
        end
        stack[#stack + 1] = { kind = "object", field_name = field_name, pending_key = nil, keys = {} }
        last_string = nil
      elseif ch == "[" then
        local top = stack[#stack]
        local field_name = top and top.kind == "object" and top.pending_key or nil
        stack[#stack + 1] = { kind = "array", field_name = field_name, keys = {} }
        last_string = nil
      elseif ch == "}" or ch == "]" then
        if #stack > 0 then
          stack[#stack] = nil
        end
        local top = stack[#stack]
        if top and top.kind == "object" then
          top.pending_key = nil
        end
        last_string = nil
      elseif ch == "," then
        local top = stack[#stack]
        if top and top.kind == "object" then
          top.pending_key = nil
        end
        last_string = nil
      end
    end
    i = i + 1
  end

  local path = {}
  local existing_keys = {}
  local active_array_field = nil

  for idx, frame in ipairs(stack) do
    if frame.kind == "object" and frame.field_name then
      path[#path + 1] = frame.field_name
    end
    if idx == #stack then
      if frame.kind == "object" then
        existing_keys = frame.keys
      elseif frame.kind == "array" then
        active_array_field = frame.field_name
      end
    end
  end

  return {
    path = path,
    existing_keys = existing_keys,
    active_array_field = active_array_field,
  }
end

--- Walk from root `MessageDescriptor` along JSON object nesting path to find the active message.
local function resolve_nested_message(schema, root_msg_name, path)
  local cur = schema and schema.messages and schema.messages[root_msg_name]
  if not cur then return nil end
  for _, seg in ipairs(path or {}) do
    local found_field = nil
    for _, f in ipairs(cur.fields or {}) do
      if f.json_name == seg or f.name == seg then
        found_field = f
        break
      end
    end
    if not found_field then return nil end
    if found_field.is_map and found_field.map_value_kind == "message" and found_field.map_value_type then
      -- Inside map value object: skip one arbitrary map key segment if needed
      cur = schema.messages[found_field.map_value_type]
      if not cur then return nil end
    elseif found_field.kind == "message" and found_field.type_name then
      cur = schema.messages[found_field.type_name]
      if not cur then return nil end
    else
      return nil
    end
  end
  return cur
end

local function find_field(msg, name)
  if not msg or type(msg.fields) ~= "table" then return nil end
  for _, f in ipairs(msg.fields) do
    if f.json_name == name or f.name == name then
      return f
    end
  end
  return nil
end

--- Provide protobuf JSON field & enum completions inside a `GRPC` request body.
---@param bufnr integer
---@param lines string[]
---@param lnum integer 0-based
---@param col integer 0-based UTF-8 byte column
---@return { isIncomplete: boolean, items: table[] }|nil
function M.complete_body(bufnr, lines, lnum, col)
  local ctx = M.resolve_block_context(bufnr, lines, lnum)
  if not ctx or not ctx.parsed_partial then return nil end
  local pp = ctx.parsed_partial
  if pp.service == "" or pp.method == "" then return nil end

  local schema, status = M.get_or_fetch(ctx)
  if not schema then
    if status == "loading" then
      return { isIncomplete = true, items = {} }
    end
    return nil
  end

  local _, method = find_service_and_method(schema, pp.service, pp.method)
  if not method or not method.input_type then return nil end

  -- Collect body text from the blank line after headers up to `(lnum, col)`
  local body_start_line1 = (ctx.block.icon_line or ctx.block.start_line) + 1
  for i = body_start_line1, lnum + 1 do
    if Utils.trim(lines[i] or "") == "" then
      body_start_line1 = i + 1
      break
    end
  end
  local chunks = {}
  for i = body_start_line1, lnum do
    chunks[#chunks + 1] = lines[i] or ""
  end
  local cur_line = lines[lnum + 1] or ""
  local prefix = cur_line:sub(1, col)
  chunks[#chunks + 1] = prefix
  local body_before = table.concat(chunks, "\n")

  local json_ctx = M.scan_json_body_context(body_before)
  local active_msg = resolve_nested_message(schema, method.input_type, json_ctx.path)
  if not active_msg then return nil end

  local items = {}

  -- 1. Enum value completion after `"field": "` / `"field": ` or inside repeated enum array `["`
  local field_name, val_partial, in_quotes
  local f1, q1, p1 = prefix:match('"([%w_%-]+)"%s*:%s*("?)([%w_%-]*)$')
  if f1 then
    field_name = f1
    in_quotes = q1 == '"'
    val_partial = p1 or ""
  elseif json_ctx.active_array_field then
    local q2, p2 = prefix:match('[%[,%s]("?)([%w_%-]*)$')
    if q2 ~= nil then
      field_name = json_ctx.active_array_field
      in_quotes = q2 == '"'
      val_partial = p2 or ""
    end
  end

  if field_name then
    local fld = find_field(active_msg, field_name)
    if fld and fld.kind == "enum" and fld.type_name and schema.enums and schema.enums[fld.type_name] then
      local en = schema.enums[fld.type_name]
      local start_col = col - #val_partial
      local end_col = ResponseCompletion.token_end(cur_line, col, "[%w_%-]")
      local has_closing_quote = in_quotes and cur_line:sub(end_col + 1, end_col + 1) == '"'
      for idx, ev in ipairs(en.values or {}) do
        if val_partial == "" or ev:lower():find(val_partial:lower(), 1, true) then
          local new_text
          if in_quotes then
            new_text = has_closing_quote and ev or (ev .. '"')
          else
            new_text = '"' .. ev .. '"'
          end
          items[#items + 1] = make_edit_item(
            ev,
            Sources.kinds.EnumMember or Sources.kinds.Value,
            "Enum " .. short_type(en.full_name),
            string.format("Canonical protobuf enum value for `%s` (`%s`).", fld.json_name, en.full_name),
            new_text,
            lnum,
            start_col,
            end_col,
            string.format("%04d", idx)
          )
        end
      end
      return { isIncomplete = false, items = items }
    elseif fld and fld.kind == "bool" then
      local start_col = col - #val_partial
      local end_col = ResponseCompletion.token_end(cur_line, col, "[%w_%-]")
      for idx, bv in ipairs({ "true", "false" }) do
        if val_partial == "" or bv:sub(1, #val_partial) == val_partial:lower() then
          items[#items + 1] = make_edit_item(
            bv,
            Sources.kinds.Keyword or Sources.kinds.Value,
            "bool (" .. fld.json_name .. ")",
            nil,
            bv,
            lnum,
            start_col,
            end_col,
            string.format("%04d", idx)
          )
        end
      end
      return { isIncomplete = false, items = items }
    end
    return nil
  end

  -- 2. Protobuf message field name completion inside JSON object
  if json_ctx.active_array_field then return nil end
  if prefix:find(":", 1, true) then return nil end

  local open_q, key_partial = prefix:match('^%s*("?)([%w_%-]*)$')
  if open_q == nil then
    -- Also support inline object syntax like `{ "na` or `, "na`
    open_q, key_partial = prefix:match('[{,]%s*("?)([%w_%-]*)$')
  end
  if open_q == nil then return nil end

  local inside_quote = open_q == '"'
  local start_col = col - #key_partial
  local end_col = ResponseCompletion.token_end(cur_line, col, "[%w_%-]")
  local has_closing_quote = inside_quote and cur_line:sub(end_col + 1, end_col + 1) == '"'
  local typed_lower = (key_partial or ""):lower()

  for idx, fld in ipairs(active_msg.fields or {}) do
    local jname = fld.json_name or fld.name
    local already_present = json_ctx.existing_keys[jname] or json_ctx.existing_keys[fld.name]
    if (not already_present or jname:lower() == typed_lower)
      and (typed_lower == "" or jname:lower():find(typed_lower, 1, true) or fld.name:lower():find(typed_lower, 1, true))
    then
      local type_desc = describe_field_type(fld)
      local example_val = example_value_for_field(fld, schema)
      local new_text
      if inside_quote then
        new_text = has_closing_quote and jname or jname
      else
        new_text = string.format('"%s": %s', jname, example_val)
      end
      local doc_parts = {
        string.format("**Message**: `%s`", active_msg.full_name),
        string.format("**Field**: `%s` (proto `%s`, #%d)", jname, fld.name, fld.number or 0),
        string.format("**Type**: `%s`", type_desc),
      }
      if fld.kind == "enum" and fld.type_name and schema.enums and schema.enums[fld.type_name] then
        doc_parts[#doc_parts + 1] = "**Values**: `" .. table.concat(schema.enums[fld.type_name].values or {}, "`, `") .. "`"
      elseif fld.kind == "message" and fld.type_name and not fld.wkt then
        doc_parts[#doc_parts + 1] = ""
        doc_parts[#doc_parts + 1] = format_message_fields_doc(schema, fld.type_name, 8)
      end
      items[#items + 1] = make_edit_item(
        jname,
        Sources.kinds.Field or Sources.kinds.Property,
        type_desc,
        table.concat(doc_parts, "\n\n"),
        new_text,
        lnum,
        start_col,
        end_col,
        string.format("%04d", idx)
      )
    end
  end

  return { isIncomplete = false, items = items }
end

--- Provide hover documentation for a gRPC service or method when schema is already cached
--- (never performs blocking network I/O during hover).
---@param bufnr integer
---@param lines string[]
---@param lnum integer 0-based
---@param col integer 0-based
---@return table|nil
function M.hover_target(bufnr, lines, lnum, col)
  local line = lines[lnum + 1] or ""
  if not line:match("^%s*[Gg][Rr][Pp][Cc]%s+") then return nil end

  local ctx = M.resolve_block_context(bufnr, lines, lnum)
  if not ctx or not ctx.cache_key or not ctx.parsed_partial then return nil end
  local cached = schema_cache[ctx.cache_key]
  if not cached or not cached.schema then return nil end

  local pp = ctx.parsed_partial
  if pp.service == "" then return nil end
  local svc, method = find_service_and_method(cached.schema, pp.service, pp.method)
  if not svc then return nil end

  -- Only fire when cursor is on the target portion (after `GRPC `)
  local _, target_start = line:find("^%s*[Gg][Rr][Pp][Cc]%s+")
  if not target_start or col < target_start then return nil end

  if method then
    local md = table.concat({
      string.format("### gRPC Method `%s/%s`", svc.full_name, method.name),
      "",
      string.format("**Mode**: %s · **Source**: %s", method_mode_label(method), cached.source_label),
      "",
      string.format("**Input (`%s`)**:", method.input_type),
      format_message_fields_doc(cached.schema, method.input_type, 12),
      "",
      string.format("**Output (`%s`)**:", method.output_type),
      format_message_fields_doc(cached.schema, method.output_type, 12),
    }, "\n")
    return { contents = { kind = "markdown", value = md } }
  end

  local methods_md = {}
  for _, m in ipairs(svc.methods or {}) do
    methods_md[#methods_md + 1] = string.format(
      "- `%s` (%s: `%s` → `%s`)",
      m.name,
      method_mode_label(m),
      short_type(m.input_type),
      short_type(m.output_type)
    )
  end
  local md = table.concat({
    string.format("### gRPC Service `%s`", svc.full_name),
    "",
    string.format("**Source**: %s · **Methods**: %d", cached.source_label, #(svc.methods or {})),
    "",
    table.concat(methods_md, "\n"),
  }, "\n")
  return { contents = { kind = "markdown", value = md } }
end

--- Handle `:Nuntio grpc <introspect|trust|clear|status>` interactive commands.
---@param subcmd? string
function M.command(subcmd)
  local action = (subcmd and subcmd ~= "") and subcmd:lower() or "introspect"

  if action == "clear" then
    M.clear()
    vim.notify("Nuntio gRPC: cleared cached schemas and session endpoint trusts.", vim.log.levels.INFO)
    return
  end

  if action == "status" then
    local cached_count = vim.tbl_count(schema_cache)
    local trusted_count = vim.tbl_count(session_trusted)
    local inflight_count = vim.tbl_count(in_flight)
    vim.notify(
      string.format(
        "Nuntio gRPC LSP: %d cached schema(s), %d trusted remote endpoint(s), %d in-flight introspection(s).",
        cached_count,
        trusted_count,
        inflight_count
      ),
      vim.log.levels.INFO
    )
    return
  end

  local bufnr = vim.api.nvim_get_current_buf()
  local lnum = vim.api.nvim_win_get_cursor(0)[1] - 1
  local lines = vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
  local ctx = M.resolve_block_context(bufnr, lines, lnum)
  if not ctx then
    vim.notify("Nuntio gRPC: place cursor inside a GRPC request block first.", vim.log.levels.WARN)
    return
  end

  if action == "trust" then
    if ctx.local_schema then
      vim.notify("Nuntio gRPC: local # @proto / # @protoset schemas do not require remote trust.", vim.log.levels.INFO)
      return
    end
    if not ctx.parsed_partial then
      vim.notify("Nuntio gRPC: could not resolve endpoint for this GRPC block.", vim.log.levels.ERROR)
      return
    end
    M.trust_endpoint(ctx.parsed_partial.authority, ctx.parsed_partial.security)
    vim.notify(
      string.format(
        "Nuntio gRPC: trusted %s (%s) for reflection LSP completion in this session.",
        ctx.parsed_partial.authority,
        ctx.parsed_partial.security
      ),
      vim.log.levels.INFO
    )
    M.get_or_fetch(ctx, { force = true })
    return
  end

  if action == "introspect" then
    if not ctx.cache_key then
      vim.notify("Nuntio gRPC: unresolved target or missing local schema in this GRPC block.", vim.log.levels.ERROR)
      return
    end
    vim.notify("Nuntio gRPC: introspecting schema…", vim.log.levels.INFO)
    M.get_or_fetch(ctx, {
      force = true,
      on_done = function(schema, err)
        if schema then
          local svc_count = #(schema.services or {})
          local method_count = 0
          for _, s in ipairs(schema.services or {}) do
            method_count = method_count + #(s.methods or {})
          end
          vim.notify(
            string.format(
              "Nuntio gRPC: loaded %d service(s), %d method(s) via %s.",
              svc_count,
              method_count,
              schema.source or "reflection"
            ),
            vim.log.levels.INFO
          )
        else
          vim.notify("Nuntio gRPC introspect failed: " .. tostring(err or "unknown error"), vim.log.levels.ERROR)
        end
      end,
    })
    return
  end

  vim.notify(
    "Nuntio gRPC: unknown subcommand '" .. tostring(subcmd) .. "'. Expected: introspect, trust, clear, or status.",
    vim.log.levels.ERROR
  )
end

return M
