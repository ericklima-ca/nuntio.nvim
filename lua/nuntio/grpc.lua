local Sensitive = require("nuntio.sensitive")
local Utils = require("nuntio.utils")

local M = {}

M.CODES_BY_NUMBER = {
  [0] = "OK",
  [1] = "CANCELLED",
  [2] = "UNKNOWN",
  [3] = "INVALID_ARGUMENT",
  [4] = "DEADLINE_EXCEEDED",
  [5] = "NOT_FOUND",
  [6] = "ALREADY_EXISTS",
  [7] = "PERMISSION_DENIED",
  [8] = "RESOURCE_EXHAUSTED",
  [9] = "FAILED_PRECONDITION",
  [10] = "ABORTED",
  [11] = "OUT_OF_RANGE",
  [12] = "UNIMPLEMENTED",
  [13] = "INTERNAL",
  [14] = "UNAVAILABLE",
  [15] = "DATA_LOSS",
  [16] = "UNAUTHENTICATED",
}

M.CODES_BY_NAME = {}
for code, name in pairs(M.CODES_BY_NUMBER) do
  M.CODES_BY_NAME[name] = code
end

local RESERVED_METADATA_KEYS = {
  ["content-type"] = true,
  ["te"] = true,
  ["host"] = true,
  ["content-length"] = true,
  ["transfer-encoding"] = true,
  ["connection"] = true,
  ["keep-alive"] = true,
  ["upgrade"] = true,
  ["proxy-connection"] = true,
}

M.ALLOWED_DIRECTIVES = {
  ["name"] = true,
  ["assert"] = true,
  ["prompt"] = true,
  ["secret"] = true,
  ["env-json-key"] = true,
  ["env-header-key"] = true,
  ["jq"] = true,
  ["proto"] = true,
  ["proto-import"] = true,
  ["protoset"] = true,
}

--- Whether a directive key configures a local gRPC protobuf schema.
---@param key string
---@return boolean
function M.is_schema_directive(key)
  return key == "proto" or key == "proto-import" or key == "protoset"
end

--- Return canonical status name for a numeric gRPC status code (0..=16).
---@param code integer
---@return string|nil
function M.code_name(code)
  return M.CODES_BY_NUMBER[code]
end

--- Return numeric gRPC status code for a canonical uppercase name (e.g. "OK", "NOT_FOUND").
---@param name string
---@return integer|nil
function M.code_from_name(name)
  if type(name) ~= "string" then return nil end
  return M.CODES_BY_NAME[name]
end

--- Format a gRPC status for UI display, e.g. "gRPC OK (0)" or "gRPC NOT_FOUND (5)".
---@param code integer
---@param name? string
---@return string
function M.format_status(code, name)
  local num = tonumber(code)
  if num == nil then
    return "gRPC ERR"
  end
  local canonical = (type(name) == "string" and name ~= "" and name) or M.CODES_BY_NUMBER[num] or "UNKNOWN"
  return string.format("gRPC %s (%d)", canonical, num)
end

--- Whether a block, request, or response uses the gRPC protocol.
---@param obj? table
---@return boolean
function M.is_grpc(obj)
  if type(obj) ~= "table" then return false end
  if obj.protocol == "grpc" then return true end
  if type(obj.method) == "string" and obj.method:upper() == "GRPC" then return true end
  return false
end

--- Build a case-insensitive effective headers/metadata map from initial metadata followed by trailers.
--- Trailers take precedence over initial metadata; repeated keys use last-value-wins.
---@param initial_metadata? { name: string, value: string, is_binary?: boolean }[]
---@param trailers? { name: string, value: string, is_binary?: boolean }[]
---@return table<string, string>
function M.build_effective_headers(initial_metadata, trailers)
  local map = {}
  local function apply(entries)
    if type(entries) ~= "table" then return end
    if vim.islist(entries) then
      for _, entry in ipairs(entries) do
        if type(entry) == "table" and type(entry.name) == "string" and entry.value ~= nil then
          local val = tostring(entry.value)
          map[entry.name:lower()] = val
          map[entry.name] = val
        end
      end
    else
      for k, v in pairs(entries) do
        local name = tostring(k)
        local val = tostring(v)
        map[name:lower()] = val
        map[name] = val
      end
    end
  end
  apply(initial_metadata)
  apply(trailers)
  return map
end

--- Lookup a metadata key on a gRPC response (initial metadata followed by trailers,
--- case-insensitive, last-value-wins, canonical base64 for `-bin` entries).
---@param resp? table
---@param name string
---@return string|nil
function M.lookup_metadata(resp, name)
  if type(resp) ~= "table" or type(name) ~= "string" or name == "" then
    return nil
  end
  local want = name:lower()
  local found = nil

  local function scan(entries)
    if type(entries) ~= "table" then return end
    if vim.islist(entries) then
      for _, entry in ipairs(entries) do
        if type(entry) == "table" and type(entry.name) == "string" and entry.name:lower() == want then
          found = tostring(entry.value or "")
        end
      end
    else
      for k, v in pairs(entries) do
        if tostring(k):lower() == want then
          found = tostring(v)
        end
      end
    end
  end

  if resp.initial_metadata ~= nil then
    scan(resp.initial_metadata)
  elseif resp.headers ~= nil then
    scan(resp.headers)
  end
  if resp.trailers ~= nil then
    scan(resp.trailers)
  end

  return found
end

--- Format gRPC status, initial metadata, and trailers for display in response headers view.
--- Sensitive metadata values are redacted when `redact ~= false`.
---@param resp table
---@param redact? boolean Defaults to true
---@return string
function M.format_raw_headers(resp, redact)
  local should_redact = redact ~= false
  local secrets = resp.secret_values
  local code = resp.grpc_status ~= nil and resp.grpc_status or resp.status
  local status_line = M.format_status(code, resp.grpc_status_name or resp.status_text)
  local lines = { status_line }

  local msg = resp.grpc_message or ""
  if msg ~= "" then
    local safe_msg = should_redact and Sensitive.sanitize_grpc_message(msg, secrets) or msg
    if safe_msg ~= "" then
      lines[#lines + 1] = "Message: " .. safe_msg
    end
  end

  if resp.http_version and resp.http_version ~= "" and resp.http_status then
    lines[#lines + 1] = string.format("Transport: %s (HTTP %d)", resp.http_version, resp.http_status)
  elseif resp.http_version and resp.http_version ~= "" then
    lines[#lines + 1] = "Transport: " .. resp.http_version
  end

  local function append_entries(title, entries)
    if type(entries) ~= "table" then return end
    local formatted = {}
    if vim.islist(entries) then
      for _, e in ipairs(entries) do
        if type(e) == "table" and type(e.name) == "string" then
          local val = tostring(e.value or "")
          if should_redact then
            val = Sensitive.redact_metadata_value(e.name, val, secrets)
          end
          formatted[#formatted + 1] = string.format("%s: %s", e.name, val)
        end
      end
    else
      local keys = vim.tbl_keys(entries)
      table.sort(keys)
      for _, k in ipairs(keys) do
        local val = tostring(entries[k] or "")
        if should_redact then
          val = Sensitive.redact_metadata_value(k, val, secrets)
        end
        formatted[#formatted + 1] = string.format("%s: %s", k, val)
      end
    end
    if #formatted > 0 then
      lines[#lines + 1] = ""
      lines[#lines + 1] = title
      for _, l in ipairs(formatted) do
        lines[#lines + 1] = l
      end
    end
  end

  local init_entries = resp.initial_metadata
  if init_entries == nil and resp.headers and next(resp.headers) ~= nil then
    local seen = {}
    init_entries = {}
    for k, v in pairs(resp.headers) do
      local low = k:lower()
      if not seen[low] then
        seen[low] = true
        init_entries[#init_entries + 1] = { name = low, value = tostring(v) }
      end
    end
    table.sort(init_entries, function(a, b) return a.name < b.name end)
  end
  append_entries("Initial Metadata:", init_entries)
  append_entries("Trailers:", resp.trailers)

  return table.concat(lines, "\n")
end

--- Validate a gRPC status assertion operator and expected literal (matching Rust parity).
---@param op string
---@param expected any
---@return boolean ok
---@return string|nil err
function M.validate_status_assertion(op, expected)
  if op == ">" or op == "<" or op == ">=" or op == "<=" then
    if type(expected) == "number" and math.floor(expected) == expected and expected >= 0 then
      return true, nil
    end
    if type(expected) == "string" then
      return false, string.format(
        "ordering comparison '%s' on gRPC status cannot use symbolic name '%s'; use a numeric code (0..=16)",
        op,
        expected
      )
    end
    return false, string.format(
      "ordering comparison '%s' on gRPC status requires a numeric code (0..=16)",
      op
    )
  elseif op == "==" or op == "!=" then
    if type(expected) == "number" and math.floor(expected) == expected and expected >= 0 then
      return true, nil
    end
    if type(expected) == "string" then
      if M.code_from_name(expected) ~= nil then
        return true, nil
      end
      return false, string.format(
        "invalid gRPC status name '%s' (expected canonical name such as OK or NOT_FOUND, or a numeric code 0..=16)",
        expected
      )
    end
    return false, "gRPC status assertion requires a canonical status name (e.g. OK) or numeric code (0..=16)"
  end
  return true, nil
end

--- Validate a protobuf identifier `[A-Za-z_][A-Za-z0-9_]*`.
---@param ident string
---@return boolean
function M.is_valid_proto_ident(ident)
  if type(ident) ~= "string" or ident == "" then return false end
  return ident:match("^[A-Za-z_][A-Za-z0-9_]*$") ~= nil
end

--- Validate a protobuf service name (package-qualified or unqualified).
---@param service string
---@return boolean
function M.is_valid_proto_service(service)
  if type(service) ~= "string" or service == "" then return false end
  if service:sub(1, 1) == "." or service:sub(-1) == "." or service:find("..", 1, true) then
    return false
  end
  for seg in service:gmatch("[^%.]+") do
    if not M.is_valid_proto_ident(seg) then return false end
  end
  return true
end

--- Validate a protobuf RPC method name (unqualified identifier, no dots).
---@param method string
---@return boolean
function M.is_valid_proto_method(method)
  return M.is_valid_proto_ident(method)
end

local function is_valid_ipv4(s)
  local parts = vim.split(s, ".", { plain = true })
  if #parts ~= 4 then return false end
  for _, p in ipairs(parts) do
    if not p:match("^%d+$") then return false end
    if #p > 1 and p:sub(1, 1) == "0" then return false end
    local n = tonumber(p)
    if not n or n < 0 or n > 255 then return false end
  end
  return true
end

local function is_valid_ipv6(s)
  if type(s) ~= "string" or s == "" then return false end
  if s:find(":::", 1, true) then return false end
  local first_dc = s:find("::", 1, true)
  local has_dc = first_dc ~= nil
  if has_dc and s:find("::", first_dc + 2, true) then
    return false
  end

  local left_str, right_str
  if has_dc then
    left_str = s:sub(1, first_dc - 1)
    right_str = s:sub(first_dc + 2)
  else
    left_str = s
    right_str = ""
  end

  local function parse_groups(str, allow_ipv4_tail)
    if str == "" then return 0, true end
    local groups = vim.split(str, ":", { plain = true })
    local count = 0
    for idx, g in ipairs(groups) do
      if g == "" then return 0, false end
      if allow_ipv4_tail and idx == #groups and g:find(".", 1, true) then
        if not is_valid_ipv4(g) then return 0, false end
        count = count + 2
      else
        if #g > 4 or not g:match("^[0-9a-fA-F]+$") then
          return 0, false
        end
        count = count + 1
      end
    end
    return count, true
  end

  local left_n, left_ok = parse_groups(left_str, not has_dc)
  if not left_ok then return false end
  local right_n, right_ok = parse_groups(right_str, true)
  if not right_ok then return false end

  if has_dc then
    return (left_n + right_n) < 8
  end
  return left_n == 8
end

local function is_valid_hostname_or_ipv4(host)
  if type(host) ~= "string" or host == "" or #host > 253 then
    return false
  end
  if host:sub(1, 1) == "." or host:find("..", 1, true) then
    return false
  end
  local trimmed = host:sub(-1) == "." and host:sub(1, -2) or host
  if trimmed == "" then return false end
  for label in trimmed:gmatch("[^%.]+") do
    if #label == 0 or #label > 63 then return false end
    if label:sub(1, 1) == "-" or label:sub(-1) == "-" then return false end
    if not label:match("^[A-Za-z0-9%-]+$") then return false end
  end
  return true
end

local function parse_port(port_str)
  if not port_str or port_str == "" or not port_str:match("^%d+$") then
    return nil, string.format("invalid port '%s' in gRPC target", tostring(port_str or ""))
  end
  local port = tonumber(port_str)
  if not port or port > 65535 then
    return nil, string.format("invalid port '%s' in gRPC target", port_str)
  end
  if port == 0 then
    return nil, "port 0 is not valid in a gRPC target"
  end
  return port, nil
end

local function parse_authority(raw_authority, default_port)
  if not raw_authority or raw_authority == "" then
    return nil, "gRPC target is missing an authority"
  end
  if raw_authority:find("@", 1, true) then
    return nil, "embedded URL credentials are not allowed in gRPC targets"
  end

  if raw_authority:sub(1, 1) == "[" then
    local close_idx = raw_authority:find("]", 2, true)
    if not close_idx then
      return nil, "unclosed IPv6 bracket '[' in gRPC target authority"
    end
    local ipv6_str = raw_authority:sub(2, close_idx - 1)
    if not is_valid_ipv6(ipv6_str) then
      return nil, string.format("invalid IPv6 address '[%s]' in gRPC target", ipv6_str)
    end
    local remainder = raw_authority:sub(close_idx + 1)
    local port
    if remainder == "" then
      if not default_port then
        return nil, "scheme-less gRPC target requires an explicit port (e.g. [::1]:50051/pkg.Service/Method)"
      end
      port = default_port
    elseif remainder:sub(1, 1) == ":" then
      local err
      port, err = parse_port(remainder:sub(2))
      if err then return nil, err end
    else
      return nil, "unexpected characters after IPv6 address in gRPC target authority"
    end
    return string.format("[%s]:%d", ipv6_str:lower(), port), nil
  end

  if raw_authority:find("]", 1, true) then
    return nil, "unexpected ']' in gRPC target authority"
  end

  local _, colon_count = raw_authority:gsub(":", "")
  if colon_count > 1 then
    return nil, "IPv6 addresses in gRPC targets must be enclosed in brackets (e.g. [::1]:50051)"
  end

  local host, port
  local colon_idx = raw_authority:find(":", 1, true)
  if colon_idx then
    host = raw_authority:sub(1, colon_idx - 1)
    if host == "" then
      return nil, "gRPC target authority is missing a host"
    end
    local err
    port, err = parse_port(raw_authority:sub(colon_idx + 1))
    if err then return nil, err end
  else
    if not default_port then
      return nil, "scheme-less gRPC target requires an explicit port (e.g. localhost:50051/pkg.Service/Method)"
    end
    host = raw_authority
    port = default_port
  end

  if not is_valid_hostname_or_ipv4(host) then
    return nil, string.format("invalid host '%s' in gRPC target", host)
  end

  return string.format("%s:%d", host:lower(), port), nil
end

--- Parse and strictly validate a fully resolved gRPC target string.
---@param raw string
---@return { authority: string, security: "plaintext"|"tls", service: string, method: string }|nil target
---@return string|nil err
function M.parse_target(raw)
  local trimmed = Utils.trim(tostring(raw or ""))
  if trimmed == "" then
    return nil, "gRPC target cannot be empty"
  end
  if trimmed:match("[%s%c]") then
    return nil, "gRPC target must not contain whitespace or control characters"
  end
  if trimmed:find("?", 1, true) then
    return nil, "query strings are not allowed in gRPC targets"
  end
  if trimmed:find("#", 1, true) then
    return nil, "URL fragments are not allowed in gRPC targets"
  end

  local security = "plaintext"
  local default_port = nil
  local rest = trimmed

  local scheme_idx = trimmed:find("://", 1, true)
  if scheme_idx then
    local scheme = trimmed:sub(1, scheme_idx - 1)
    rest = trimmed:sub(scheme_idx + 3)
    local lower_scheme = scheme:lower()
    if lower_scheme == "grpc" then
      security = "plaintext"
      default_port = 80
    elseif lower_scheme == "grpcs" then
      security = "tls"
      default_port = 443
    elseif scheme == "" then
      return nil, "missing scheme before '://' in gRPC target (expected grpc:// or grpcs://)"
    else
      return nil, string.format(
        "unsupported scheme '%s' in gRPC target (expected grpc://, grpcs://, or scheme-less host:port)",
        scheme
      )
    end
  end

  if rest:sub(1, 1) == "/" then
    return nil, "gRPC target is missing an authority"
  end

  local slash_idx = rest:find("/", 1, true)
  if not slash_idx then
    local _, auth_err = parse_authority(rest, default_port)
    if auth_err then return nil, auth_err end
    return nil, "gRPC target is missing service and method path (expected /<service>/<method>)"
  end

  local raw_authority = rest:sub(1, slash_idx - 1)
  local path = rest:sub(slash_idx)

  local authority, auth_err = parse_authority(raw_authority, default_port)
  if auth_err then
    return nil, auth_err
  end

  if path:sub(-1) == "/" then
    if path == "/" then
      return nil, "gRPC target is missing service and method names"
    end
    local segs = vim.split(path:sub(2), "/", { plain = true })
    if #segs == 2 and segs[2] == "" then
      return nil, "gRPC target is missing a method name (trailing slash)"
    end
    return nil, "trailing slash is not allowed in gRPC target path"
  end

  local segs = vim.split(path:sub(2), "/", { plain = true })
  if #segs == 1 then
    return nil, "gRPC target is missing a method name (expected /<service>/<method>)"
  elseif #segs ~= 2 then
    return nil, "unexpected path segments in gRPC target (expected exactly /<service>/<method>)"
  end

  local service, method = segs[1], segs[2]
  if service == "" then
    return nil, "gRPC target is missing a service name"
  end
  if method == "" then
    return nil, "gRPC target is missing a method name"
  end
  if not M.is_valid_proto_service(service) then
    return nil, string.format("malformed protobuf service name '%s'", service)
  end
  if not M.is_valid_proto_method(method) then
    return nil, string.format("malformed protobuf method name '%s'", method)
  end

  return {
    authority = authority,
    security = security,
    service = service,
    method = method,
  }, nil
end

--- Phase-1 (document-level) validation for gRPC targets that may contain `{{...}}` variables.
---@param raw string
---@return boolean ok
---@return string|nil err
function M.validate_target_template(raw)
  local trimmed = Utils.trim(tostring(raw or ""))
  if trimmed == "" then
    return false, "gRPC target cannot be empty"
  end
  if not trimmed:find("{{", 1, true) then
    local target, err = M.parse_target(trimmed)
    return target ~= nil, err
  end
  if trimmed:find("?", 1, true) then
    return false, "query strings are not allowed in gRPC targets"
  end
  if trimmed:find("#", 1, true) then
    return false, "URL fragments are not allowed in gRPC targets"
  end
  if trimmed:sub(-1) == "/" then
    return false, "trailing slash is not allowed in gRPC target path"
  end
  local scheme_idx = trimmed:find("://", 1, true)
  if scheme_idx then
    local scheme = trimmed:sub(1, scheme_idx - 1)
    if not scheme:find("{{", 1, true) then
      local lower = scheme:lower()
      if scheme == "" then
        return false, "missing scheme before '://' in gRPC target (expected grpc:// or grpcs://)"
      elseif lower ~= "grpc" and lower ~= "grpcs" then
        return false, string.format(
          "unsupported scheme '%s' in gRPC target (expected grpc://, grpcs://, or scheme-less host:port)",
          scheme
        )
      end
    end
    local after_scheme = trimmed:sub(scheme_idx + 3)
    local slash_idx = after_scheme:find("/", 1, true)
    local auth_part = slash_idx and after_scheme:sub(1, slash_idx - 1) or after_scheme
    if auth_part:find("@", 1, true) then
      return false, "embedded URL credentials are not allowed in gRPC targets"
    end
  else
    local slash_idx = trimmed:find("/", 1, true)
    local auth_part = slash_idx and trimmed:sub(1, slash_idx - 1) or trimmed
    if auth_part:find("@", 1, true) then
      return false, "embedded URL credentials are not allowed in gRPC targets"
    end
  end
  return true, nil
end

--- Validate and normalize a gRPC metadata key.
---@param raw_key string
---@return string|nil normalized_key
---@return string|nil err
function M.validate_metadata_key(raw_key)
  local trimmed = Utils.trim(tostring(raw_key or ""))
  if trimmed == "" then
    return nil, "gRPC metadata key cannot be empty"
  end
  local normalized = trimmed:lower()
  if normalized:sub(1, 1) == ":" then
    return nil, string.format("reserved HTTP/2 pseudo-header '%s' cannot be set in gRPC metadata", normalized)
  end
  if normalized:sub(1, 5) == "grpc-" or RESERVED_METADATA_KEYS[normalized] then
    return nil, string.format("reserved transport-managed metadata key '%s' cannot be overridden", normalized)
  end
  if not normalized:match("^[a-z0-9%.%_%-]+$") then
    return nil, string.format(
      "invalid gRPC metadata key '%s' (allowed characters: a-z, 0-9, '-', '_', '.')",
      normalized
    )
  end
  if normalized == "-bin" then
    return nil, "binary gRPC metadata key '-bin' requires a name prefix before '-bin'"
  end
  return normalized, nil
end

--- Strictly decode and canonicalize standard base64 (accepting padded or unpadded).
---@param input string
---@return string|nil canonical_b64
---@return string|nil raw_bytes
function M.validate_strict_base64(input)
  local trimmed = Utils.trim(tostring(input or ""))
  if trimmed == "" then
    return "", ""
  end
  if not trimmed:match("^[A-Za-z0-9+/]+=*$") then
    return nil, nil
  end
  local rem = #trimmed % 4
  if rem == 1 then
    return nil, nil
  end
  local has_pad = trimmed:find("=", 1, true) ~= nil
  local padded = trimmed
  if has_pad then
    if rem ~= 0 then return nil, nil end
    local pad_start = trimmed:find("=", 1, true)
    if #trimmed - pad_start + 1 > 2 then return nil, nil end
  else
    if rem == 2 then
      padded = trimmed .. "=="
    elseif rem == 3 then
      padded = trimmed .. "="
    end
  end

  local ok, decoded = pcall(vim.base64.decode, padded)
  if not ok or type(decoded) ~= "string" then
    return nil, nil
  end
  local canonical = vim.base64.encode(decoded)
  if canonical ~= padded then
    return nil, nil
  end
  return canonical, decoded
end

--- Validate a single gRPC metadata `(key, value)` pair without echoing sensitive values.
---@param raw_key string
---@param raw_value string
---@return { name: string, value: string, is_binary: boolean }|nil entry
---@return string|nil err
function M.validate_metadata_entry(raw_key, raw_value)
  local key, key_err = M.validate_metadata_key(raw_key)
  if key_err then return nil, key_err end

  local val = tostring(raw_value or "")
  if key:sub(-4) == "-bin" then
    local canonical = M.validate_strict_base64(val)
    if not canonical then
      return nil, string.format("binary metadata '%s' must contain valid base64 data", key)
    end
    return { name = key, value = canonical, is_binary = true }, nil
  end

  for i = 1, #val do
    local b = val:byte(i)
    if b < 0x20 or b > 0x7E then
      return nil, string.format(
        "ASCII metadata '%s' contains invalid non-ASCII or control characters (use a '-bin' key with base64 for binary values)",
        key
      )
    end
  end

  return { name = key, value = val, is_binary = false }, nil
end

--- Check whether a `# @<directive>` key is supported on a GRPC block.
---@param key string
---@return boolean supported
---@return string|nil reason
function M.check_directive(key)
  if M.ALLOWED_DIRECTIVES[key] then
    return true, nil
  end
  if key == "cookie-jar" or key == "no-cookie-jar" then
    return false, "cookie directives are HTTP-only and not supported for gRPC requests"
  end
  if key == "openapi" then
    return false, "# @openapi is HTTP-only and not supported for gRPC requests"
  end
  if key == "load" or key == "data" or key == "scenario" or key == "steps" or key == "think" or key == "load-mix" then
    return false, "load-testing directives are not supported for gRPC requests"
  end
  if key:sub(1, 5) == "curl-" then
    return false, "curl directives (# @curl-*) are HTTP-only and not supported for gRPC requests"
  end
  return false, string.format("directive '# @%s' is not supported for gRPC requests", key)
end

return M
