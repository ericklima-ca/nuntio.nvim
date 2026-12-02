local Utils = require("nuntio.utils")

local M = {}

local HTTP_METHODS_ORDER = { "GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS" }
local HTTP_METHOD_SET = {}
for idx, m in ipairs(HTTP_METHODS_ORDER) do
  HTTP_METHOD_SET[m:lower()] = { upper = m, order = idx }
end

---@class NuntioOpenApiParam
---@field name string
---@field in_loc "path"|"query"|"header"|"cookie"
---@field required boolean
---@field description string
---@field schema table
---@field example? any

---@class NuntioOpenApiEndpoint
---@field id string
---@field method string
---@field path string
---@field summary string
---@field description string
---@field operation_id? string
---@field tags string[]
---@field deprecated boolean
---@field parameters NuntioOpenApiParam[]
---@field request_body? { content_type: string, required: boolean, schema: table, example?: any }
---@field responses table<string, { description: string, content_type?: string, schema?: table }>
---@field security string[]
---@field spec_title string
---@field base_url string

---@class NuntioOpenApiSpec
---@field title string
---@field version string
---@field spec_version string
---@field description string
---@field source string
---@field base_url string
---@field base_path string
---@field servers string[]
---@field endpoints NuntioOpenApiEndpoint[]
---@field by_tag table<string, NuntioOpenApiEndpoint[]>
---@field tag_order string[]
---@field raw table

--- Unescape RFC 6901 JSON Pointer segment (`~1` -> `/`, `~0` -> `~`).
---@param seg string
---@return string
local function unescape_pointer(seg)
  return (seg:gsub("~1", "/"):gsub("~0", "~"))
end

--- Resolve a local JSON Pointer `$ref` (`#/components/schemas/Product`) inside `raw_doc`.
---@param raw_doc table
---@param ref_str string
---@return any|nil
function M.resolve_ref(raw_doc, ref_str)
  if type(raw_doc) ~= "table" or type(ref_str) ~= "string" then
    return nil
  end
  if ref_str:sub(1, 2) ~= "#/" then
    return nil
  end
  local curr = raw_doc
  for seg in ref_str:sub(3):gmatch("[^/]+") do
    if type(curr) ~= "table" then
      return nil
    end
    local key = unescape_pointer(seg)
    local next_val = curr[key]
    if next_val == nil then
      local num = tonumber(key)
      if num ~= nil then
        next_val = curr[num + 1]
      end
    end
    curr = next_val
    if curr == nil then
      return nil
    end
  end
  return curr
end

--- Deeply resolve an OpenAPI schema (`$ref`, `allOf`, `oneOf`, `anyOf`) with cycle protection.
---@param raw_doc table
---@param schema? table
---@param depth? integer
---@param visited? table<string, boolean>
---@return table
function M.resolve_schema(raw_doc, schema, depth, visited)
  depth = depth or 0
  visited = visited or {}
  if type(schema) ~= "table" or depth > 8 then
    return {}
  end

  if type(schema["$ref"]) == "string" then
    local ref = schema["$ref"]
    if visited[ref] then
      return { type = "object", _circular = ref }
    end
    local target = M.resolve_ref(raw_doc, ref)
    if type(target) == "table" then
      local next_visited = vim.tbl_extend("force", {}, visited)
      next_visited[ref] = true
      local resolved = M.resolve_schema(raw_doc, target, depth + 1, next_visited)
      -- Allow sibling description/example in OpenAPI 3.1
      if schema.description and not resolved.description then
        resolved.description = schema.description
      end
      if schema.example ~= nil and resolved.example == nil then
        resolved.example = schema.example
      end
      return resolved
    end
  end

  local out = {}
  for k, v in pairs(schema) do
    if k ~= "allOf" and k ~= "oneOf" and k ~= "anyOf" and k ~= "properties" and k ~= "items" then
      out[k] = v
    end
  end

  -- Handle OpenAPI 3.1 nullable type array e.g. type: ["string", "null"]
  if type(out.type) == "table" then
    for _, t in ipairs(out.type) do
      if t ~= "null" then
        out.type = t
        break
      end
    end
  end

  -- Merge allOf schemas
  if type(schema.allOf) == "table" then
    out.properties = out.properties or {}
    local req_set = {}
    if type(out.required) == "table" then
      for _, r in ipairs(out.required) do req_set[r] = true end
    end
    for _, sub in ipairs(schema.allOf) do
      local rsub = M.resolve_schema(raw_doc, sub, depth + 1, visited)
      if rsub.type and not out.type then out.type = rsub.type end
      if type(rsub.properties) == "table" then
        for pk, pv in pairs(rsub.properties) do
          out.properties[pk] = pv
        end
      end
      if type(rsub.required) == "table" then
        for _, r in ipairs(rsub.required) do req_set[r] = true end
      end
    end
    local req_list = {}
    for r in pairs(req_set) do table.insert(req_list, r) end
    table.sort(req_list)
    if #req_list > 0 then
      out.required = req_list
    end
    if next(out.properties) ~= nil and not out.type then
      out.type = "object"
    end
  end

  -- Handle oneOf / anyOf by selecting the first non-null branch
  local union = schema.oneOf or schema.anyOf
  if type(union) == "table" and #union > 0 then
    for _, branch in ipairs(union) do
      local rb = M.resolve_schema(raw_doc, branch, depth + 1, visited)
      if rb.type ~= "null" then
        for k, v in pairs(rb) do
          if out[k] == nil then out[k] = v end
        end
        break
      end
    end
  end

  -- Resolve properties
  if type(schema.properties) == "table" then
    out.properties = out.properties or {}
    for pk, pv in pairs(schema.properties) do
      out.properties[pk] = M.resolve_schema(raw_doc, pv, depth + 1, visited)
    end
    if not out.type then
      out.type = "object"
    end
  end

  -- Resolve array items
  if type(schema.items) == "table" then
    out.items = M.resolve_schema(raw_doc, schema.items, depth + 1, visited)
    if not out.type then
      out.type = "array"
    end
  end

  return out
end

--- Build a Lua example value from a resolved OpenAPI schema.
---@param schema? table
---@param depth? integer
---@return any
function M.build_example_value(schema, depth)
  depth = depth or 0
  if type(schema) ~= "table" or depth > 5 then
    return {}
  end

  if schema.example ~= nil and schema.example ~= vim.NIL then
    return schema.example
  end
  if schema.default ~= nil and schema.default ~= vim.NIL then
    return schema.default
  end
  if type(schema.enum) == "table" and schema.enum[1] ~= nil then
    return schema.enum[1]
  end

  local t = schema.type
  if not t then
    if type(schema.properties) == "table" then
      t = "object"
    elseif type(schema.items) == "table" then
      t = "array"
    else
      t = "string"
    end
  end

  if t == "object" then
    local obj = {}
    if type(schema.properties) == "table" then
      for k, prop in pairs(schema.properties) do
        if not prop.readOnly then
          obj[k] = M.build_example_value(prop, depth + 1)
        end
      end
    end
    return obj
  elseif t == "array" then
    if type(schema.items) == "table" then
      return { M.build_example_value(schema.items, depth + 1) }
    end
    return {}
  elseif t == "integer" or t == "number" then
    return 0
  elseif t == "boolean" then
    return false
  elseif t == "string" then
    local fmt = (schema.format or ""):lower()
    if fmt == "uuid" then return "{{$uuid}}"
    elseif fmt == "email" then return "user@example.com"
    elseif fmt == "date" then return "{{$date}}"
    elseif fmt == "date-time" then return "{{$isoTimestamp}}"
    elseif fmt == "uri" or fmt == "url" then return "https://example.com"
    end
    return ""
  end

  return ""
end

--- Render a deterministic, required-fields-first JSON example body string from a schema.
---@param schema table
---@param explicit_example? any
---@return string
function M.generate_json_body(schema, explicit_example)
  if explicit_example ~= nil and explicit_example ~= vim.NIL then
    if type(explicit_example) == "string" then
      return Utils.format_json(explicit_example)
    end
    return Utils.json_encode(explicit_example, true)
  end

  if type(schema) ~= "table" then
    return "{}"
  end

  -- Custom deterministic serializer for top-level object so required fields appear first
  local function encode_node(sch, depth)
    depth = depth or 0
    local pad = string.rep("  ", depth)
    local inner = string.rep("  ", depth + 1)

    if sch.example ~= nil and sch.example ~= vim.NIL then
      if type(sch.example) == "table" and next(sch.example) == nil and sch.type == "array" then
        return "[]"
      end
      return Utils.json_encode(sch.example, type(sch.example) == "table")
    end
    if sch.default ~= nil and sch.default ~= vim.NIL then
      if type(sch.default) == "table" and next(sch.default) == nil and sch.type == "array" then
        return "[]"
      end
      return Utils.json_encode(sch.default, type(sch.default) == "table")
    end
    if type(sch.enum) == "table" and sch.enum[1] ~= nil then
      return vim.json.encode(sch.enum[1])
    end

    local t = sch.type or (type(sch.properties) == "table" and "object") or (type(sch.items) == "table" and "array") or "string"
    if t == "object" and type(sch.properties) == "table" and depth < 5 then
      local req_set = {}
      if type(sch.required) == "table" then
        for _, r in ipairs(sch.required) do req_set[r] = true end
      end
      local keys = {}
      for k, prop in pairs(sch.properties) do
        if not prop.readOnly then
          table.insert(keys, k)
        end
      end
      if #keys == 0 then return "{}" end
      table.sort(keys, function(a, b)
        local ra, rb = req_set[a] == true, req_set[b] == true
        if ra ~= rb then return ra end
        return a < b
      end)
      local parts = {}
      for _, k in ipairs(keys) do
        local v_str = encode_node(sch.properties[k], depth + 1)
        table.insert(parts, inner .. vim.json.encode(k) .. ": " .. v_str)
      end
      return "{\n" .. table.concat(parts, ",\n") .. "\n" .. pad .. "}"
    elseif t == "array" and type(sch.items) == "table" and depth < 5 then
      local elem = encode_node(sch.items, depth + 1)
      return "[\n" .. inner .. elem .. "\n" .. pad .. "]"
    end

    return vim.json.encode(M.build_example_value(sch, depth))
  end

  local raw = encode_node(schema, 0)
  return Utils.format_json(raw)
end

--- Extract security header hints from OpenAPI security schemes + requirements.
---@param raw_doc table
---@param op_security? table[]
---@return string[] headers
local function resolve_security_headers(raw_doc, op_security)
  local reqs = op_security
  if reqs == nil then
    reqs = raw_doc.security
  end
  if type(reqs) ~= "table" or #reqs == 0 then
    return {}
  end

  local schemes = (raw_doc.components and raw_doc.components.securitySchemes) or raw_doc.securityDefinitions or {}
  local headers = {}
  local seen = {}

  -- Inspect first security requirement object
  local first = reqs[1]
  if type(first) ~= "table" then
    return {}
  end

  for scheme_name in pairs(first) do
    local scheme = schemes[scheme_name]
    if type(scheme) == "table" then
      if type(scheme["$ref"]) == "string" then
        scheme = M.resolve_ref(raw_doc, scheme["$ref"]) or scheme
      end
      local stype = (scheme.type or ""):lower()
      local hdr = nil
      if stype == "http" then
        local http_scheme = (scheme.scheme or "bearer"):lower()
        if http_scheme == "bearer" then
          hdr = "Authorization: Bearer {{token}}"
        elseif http_scheme == "basic" then
          hdr = "Authorization: Basic {{credentials}}"
        end
      elseif stype == "apikey" and (scheme["in"] or ""):lower() == "header" and scheme.name then
        local vname = scheme.name:lower():gsub("[^%w]+", "_")
        hdr = string.format("%s: {{%s}}", scheme.name, vname)
      elseif stype == "oauth2" or stype == "openidconnect" then
        hdr = "Authorization: Bearer {{token}}"
      end
      if hdr and not seen[hdr] then
        seen[hdr] = true
        table.insert(headers, hdr)
      end
    end
  end
  return headers
end

--- Parse a raw OpenAPI 3.x or Swagger 2.0 table into a normalized `NuntioOpenApiSpec`.
---@param raw_doc table
---@param source? string File path or URL
---@return NuntioOpenApiSpec|nil spec, string|nil err
function M.parse(raw_doc, source)
  if type(raw_doc) ~= "table" then
    return nil, "specification root must be a mapping/object"
  end

  local is_oa3 = type(raw_doc.openapi) == "string"
  local is_sw2 = type(raw_doc.swagger) == "string"
  if not is_oa3 and not is_sw2 and type(raw_doc.paths) ~= "table" then
    return nil, "not a recognized OpenAPI 3.x or Swagger 2.0 specification (missing openapi/swagger/paths)"
  end

  local info = type(raw_doc.info) == "table" and raw_doc.info or {}
  local title = tostring(info.title or "OpenAPI")
  local version = tostring(info.version or "")
  local spec_version = tostring(raw_doc.openapi or raw_doc.swagger or "3.0")

  -- Extract servers / base URL and base path
  local servers = {}
  local base_url = ""
  local base_path = ""
  if type(raw_doc.servers) == "table" then
    for _, srv in ipairs(raw_doc.servers) do
      if type(srv) == "table" and type(srv.url) == "string" and srv.url ~= "" then
        local u = srv.url:gsub("/+$", "")
        table.insert(servers, u)
      end
    end
    base_url = servers[1] or ""
  elseif is_sw2 then
    local scheme = (type(raw_doc.schemes) == "table" and raw_doc.schemes[1]) or "https"
    local host = raw_doc.host or ""
    local bp = (raw_doc.basePath or ""):gsub("/+$", "")
    base_path = bp
    if host ~= "" then
      base_url = scheme .. "://" .. host .. bp
      table.insert(servers, base_url)
    end
  end

  if base_path == "" and base_url ~= "" then
    local path_part = base_url:match("^https?://[^/]+(/.*)$")
    if path_part then
      base_path = path_part:gsub("/+$", "")
    end
  end

  local endpoints = {}
  local by_tag = {}
  local tag_order = {}
  local tag_seen = {}

  -- Respect explicit top-level tag order if defined
  if type(raw_doc.tags) == "table" then
    for _, t in ipairs(raw_doc.tags) do
      if type(t) == "table" and type(t.name) == "string" and t.name ~= "" and not tag_seen[t.name] then
        tag_seen[t.name] = true
        table.insert(tag_order, t.name)
        by_tag[t.name] = {}
      end
    end
  end

  local paths = type(raw_doc.paths) == "table" and raw_doc.paths or {}
  local sorted_paths = vim.tbl_keys(paths)
  table.sort(sorted_paths)

  for _, path_key in ipairs(sorted_paths) do
    local path_item = paths[path_key]
    if type(path_item) == "table" then
      if type(path_item["$ref"]) == "string" then
        path_item = M.resolve_ref(raw_doc, path_item["$ref"]) or path_item
      end

      -- Collect path-level parameters
      local path_params = {}
      if type(path_item.parameters) == "table" then
        for _, p in ipairs(path_item.parameters) do
          if type(p) == "table" then
            if type(p["$ref"]) == "string" then
              p = M.resolve_ref(raw_doc, p["$ref"]) or p
            end
            table.insert(path_params, p)
          end
        end
      end

      for _, method_upper in ipairs(HTTP_METHODS_ORDER) do
        local op = path_item[method_upper:lower()] or path_item[method_upper]
        if type(op) == "table" then
          -- Merge path + operation parameters (operation overrides same name+in)
          local merged_params = {}
          local param_index = {}
          local swagger_body_param = nil
          local swagger_form_params = {}

          local function add_param(raw_p)
            if type(raw_p) ~= "table" then return end
            local p = raw_p
            if type(p["$ref"]) == "string" then
              p = M.resolve_ref(raw_doc, p["$ref"]) or p
            end
            local loc = (p["in"] or "query"):lower()
            if loc == "body" then
              swagger_body_param = p
              return
            elseif loc == "formdata" then
              table.insert(swagger_form_params, p)
              return
            end
            if type(p.name) ~= "string" or p.name == "" then return end
            local norm = {
              name = p.name,
              in_loc = loc,
              required = p.required == true or loc == "path",
              description = tostring(p.description or ""),
              schema = M.resolve_schema(raw_doc, p.schema or { type = p.type, format = p.format, enum = p.enum, default = p.default }),
              example = p.example,
            }
            local key = loc .. ":" .. p.name
            if param_index[key] then
              merged_params[param_index[key]] = norm
            else
              table.insert(merged_params, norm)
              param_index[key] = #merged_params
            end
          end

          for _, pp in ipairs(path_params) do add_param(pp) end
          if type(op.parameters) == "table" then
            for _, op_p in ipairs(op.parameters) do add_param(op_p) end
          end

          -- Extract requestBody (OpenAPI 3.x or Swagger 2.0 body/formData)
          local request_body = nil
          if type(op.requestBody) == "table" then
            local rb = op.requestBody
            if type(rb["$ref"]) == "string" then
              rb = M.resolve_ref(raw_doc, rb["$ref"]) or rb
            end
            local content = type(rb.content) == "table" and rb.content or {}
            local chosen_ct, chosen_media = nil, nil
            for _, pref in ipairs({ "application/json", "multipart/form-data", "application/x-www-form-urlencoded" }) do
              if type(content[pref]) == "table" then
                chosen_ct, chosen_media = pref, content[pref]
                break
              end
            end
            if not chosen_ct then
              for ct, media in pairs(content) do
                if ct:match("%+json") and type(media) == "table" then
                  chosen_ct, chosen_media = ct, media
                  break
                end
              end
            end
            if not chosen_ct then
              for ct, media in pairs(content) do
                if type(media) == "table" then
                  chosen_ct, chosen_media = ct, media
                  break
                end
              end
            end
            if chosen_ct and chosen_media then
              local ex = chosen_media.example
              if ex == nil and type(chosen_media.examples) == "table" then
                for _, ex_obj in pairs(chosen_media.examples) do
                  if type(ex_obj) == "table" and ex_obj.value ~= nil then
                    ex = ex_obj.value
                    break
                  end
                end
              end
              request_body = {
                content_type = chosen_ct,
                required = rb.required == true,
                schema = M.resolve_schema(raw_doc, chosen_media.schema),
                example = ex,
              }
            end
          elseif swagger_body_param then
            request_body = {
              content_type = "application/json",
              required = swagger_body_param.required == true,
              schema = M.resolve_schema(raw_doc, swagger_body_param.schema),
              example = swagger_body_param.example,
            }
          elseif #swagger_form_params > 0 then
            local props = {}
            local reqs = {}
            for _, fp in ipairs(swagger_form_params) do
              if fp.name then
                props[fp.name] = { type = fp.type or "string", description = fp.description }
                if fp.required then table.insert(reqs, fp.name) end
              end
            end
            request_body = {
              content_type = "application/x-www-form-urlencoded",
              required = #reqs > 0,
              schema = { type = "object", properties = props, required = reqs },
            }
          end

          -- Extract responses summary
          local responses = {}
          if type(op.responses) == "table" then
            for code, r_obj in pairs(op.responses) do
              if type(r_obj) == "table" then
                if type(r_obj["$ref"]) == "string" then
                  r_obj = M.resolve_ref(raw_doc, r_obj["$ref"]) or r_obj
                end
                local r_ct, r_schema = nil, nil
                if type(r_obj.content) == "table" then
                  local media = r_obj.content["application/json"]
                  if media then
                    r_ct = "application/json"
                    r_schema = M.resolve_schema(raw_doc, media.schema)
                  else
                    for ct, m in pairs(r_obj.content) do
                      if type(m) == "table" then
                        r_ct = ct
                        r_schema = M.resolve_schema(raw_doc, m.schema)
                        break
                      end
                    end
                  end
                elseif type(r_obj.schema) == "table" then
                  r_ct = "application/json"
                  r_schema = M.resolve_schema(raw_doc, r_obj.schema)
                end
                responses[tostring(code)] = {
                  description = tostring(r_obj.description or ""),
                  content_type = r_ct,
                  schema = r_schema,
                }
              end
            end
          end

          local op_tags = {}
          if type(op.tags) == "table" and #op.tags > 0 then
            for _, t in ipairs(op.tags) do
              if type(t) == "string" and t ~= "" then
                table.insert(op_tags, t)
              end
            end
          end
          if #op_tags == 0 then
            op_tags = { "default" }
          end

          local ep = {
            id = method_upper .. " " .. path_key,
            method = method_upper,
            path = path_key,
            summary = Utils.trim(tostring(op.summary or op.operationId or "")),
            description = Utils.trim(tostring(op.description or "")),
            operation_id = type(op.operationId) == "string" and op.operationId or nil,
            tags = op_tags,
            deprecated = op.deprecated == true,
            parameters = merged_params,
            request_body = request_body,
            responses = responses,
            security = resolve_security_headers(raw_doc, op.security),
            spec_title = title,
            base_url = base_url,
          }

          table.insert(endpoints, ep)

          local primary_tag = op_tags[1]
          if not tag_seen[primary_tag] then
            tag_seen[primary_tag] = true
            table.insert(tag_order, primary_tag)
            by_tag[primary_tag] = {}
          end
          table.insert(by_tag[primary_tag], ep)
        end
      end
    end
  end

  -- Prune empty tags declared in root.tags that have no endpoints
  local active_tags = {}
  for _, t in ipairs(tag_order) do
    if by_tag[t] and #by_tag[t] > 0 then
      table.insert(active_tags, t)
    end
  end

  return {
    title = title,
    version = version,
    spec_version = spec_version,
    description = Utils.trim(tostring(info.description or "")),
    source = source or "",
    base_url = base_url,
    base_path = base_path,
    servers = servers,
    endpoints = endpoints,
    by_tag = by_tag,
    tag_order = active_tags,
    raw = raw_doc,
  }, nil
end

--- Detect the preferred base URL variable name from an HTTP buffer's `@var` declarations.
---@param bufnr? integer
---@param default_var? string
---@return string
function M.detect_base_url_var(bufnr, default_var)
  default_var = default_var or "BASE"
  if bufnr and vim.api.nvim_buf_is_valid(bufnr) and Utils.is_http_document(bufnr) then
    local Document = require("nuntio.parser.document")
    local lines = vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
    local _, doc_vars = Document.parse_document(lines)
    if doc_vars then
      for _, candidate in ipairs({ "BASE", "baseUrl", "base_url", "BASE_URL", "apiUrl", "API_URL", "host", "HOST" }) do
        if doc_vars[candidate] ~= nil then
          return candidate
        end
      end
    end
  end
  return default_var
end

--- Generate clean `.http` request lines for an OpenAPI endpoint.
---@param ep NuntioOpenApiEndpoint
---@param opts? { base_url_var?: string, use_literal_base_url?: boolean, bufnr?: integer }
---@return string[]
function M.generate_request_lines(ep, opts)
  opts = opts or {}
  local lines = {}

  -- Heading
  local heading = (ep.summary and ep.summary ~= "") and ep.summary or (ep.method .. " " .. ep.path)
  table.insert(lines, "### " .. heading)

  -- Convert OpenAPI `{id}` path params to Nuntio `{{id}}` variables
  local req_path = ep.path:gsub("{([%w_%-]+)}", "{{%1}}")

  -- Append required query parameters cleanly
  local query_parts = {}
  for _, p in ipairs(ep.parameters or {}) do
    if p.in_loc == "query" and p.required then
      local sample = p.example or (p.schema and p.schema.default)
      if sample ~= nil then
        table.insert(query_parts, string.format("%s=%s", p.name, tostring(sample)))
      else
        table.insert(query_parts, string.format("%s={{%s}}", p.name, p.name))
      end
    end
  end
  if #query_parts > 0 then
    req_path = req_path .. "?" .. table.concat(query_parts, "&")
  end

  local base_prefix
  if opts.use_literal_base_url and ep.base_url and ep.base_url ~= "" then
    base_prefix = ep.base_url
  else
    local var_name = opts.base_url_var or M.detect_base_url_var(opts.bufnr, "BASE")
    base_prefix = "{{" .. var_name .. "}}"
  end

  table.insert(lines, string.format("%s %s%s", ep.method, base_prefix, req_path))

  -- Security headers
  local added_headers = {}
  for _, hdr in ipairs(ep.security or {}) do
    local k = hdr:match("^([^:]+)")
    if k then added_headers[k:lower()] = true end
    table.insert(lines, hdr)
  end

  -- Required header parameters
  for _, p in ipairs(ep.parameters or {}) do
    if p.in_loc == "header" and p.required and not added_headers[p.name:lower()] then
      added_headers[p.name:lower()] = true
      local vname = p.name:lower():gsub("[^%w]+", "_")
      table.insert(lines, string.format("%s: {{%s}}", p.name, vname))
    end
  end

  -- Request body & Content-Type
  if ep.request_body then
    local ct = ep.request_body.content_type or "application/json"
    if not added_headers["content-type"] then
      table.insert(lines, "Content-Type: " .. ct)
    end
    table.insert(lines, "")

    if ct:match("json") then
      local json_str = M.generate_json_body(ep.request_body.schema, ep.request_body.example)
      for _, l in ipairs(Utils.split_lines(json_str)) do
        table.insert(lines, l)
      end
    elseif ct:match("x%-www%-form%-urlencoded") then
      local props = (ep.request_body.schema and ep.request_body.schema.properties) or {}
      local form_pairs = {}
      local keys = vim.tbl_keys(props)
      table.sort(keys)
      for _, k in ipairs(keys) do
        table.insert(form_pairs, string.format("%s={{%s}}", k, k))
      end
      table.insert(lines, table.concat(form_pairs, "&"))
    elseif ct:match("multipart/form%-data") then
      local props = (ep.request_body.schema and ep.request_body.schema.properties) or {}
      local keys = vim.tbl_keys(props)
      table.sort(keys)
      for _, k in ipairs(keys) do
        local prop = props[k]
        if prop and prop.format == "binary" then
          table.insert(lines, string.format("%s = < ./file.bin", k))
        else
          table.insert(lines, string.format("%s = {{%s}}", k, k))
        end
      end
    end
  end

  return lines
end

--- Extract the URL path component from a raw `.http` URL (handles `https://host/p`, `{{BASE}}/p`, `/p`, `?query`).
---@param raw_url? string
---@param base_path? string
---@return string
function M.extract_url_path(raw_url, base_path)
  local u = Utils.trim(raw_url or "")
  if u == "" then return "" end
  -- Strip query string and fragment
  u = u:gsub("[?#].*$", "")
  -- Strip scheme + host (`https://api.example.com/api/products` -> `/api/products`)
  local after_host = u:match("^https?://[^/]+(/.*)$")
  if after_host then
    u = after_host
  elseif u:match("^https?://[^/]+$") then
    u = "/"
  else
    -- Strip leading `{{BASE}}` or `{{baseUrl}}` variable prefix
    local after_var = u:match("^{{[^}]+}}(/.*)$")
    if after_var then
      u = after_var
    elseif u:match("^{{[^}]+}}$") then
      u = "/"
    end
  end

  if u ~= "/" then
    u = u:gsub("/+$", "")
  end

  -- Optionally strip spec base_path prefix if matched
  if base_path and base_path ~= "" and base_path ~= "/" then
    local norm_bp = base_path:gsub("/+$", "")
    if u == norm_bp then
      return "/"
    elseif u:sub(1, #norm_bp + 1) == norm_bp .. "/" then
      return u:sub(#norm_bp + 1)
    end
  end

  return u
end

--- Check whether a concrete/templated request path matches an OpenAPI path template (e.g. `/api/products/{id}`).
---@param template_path string
---@param actual_path string
---@return boolean matched, integer specificity (higher = more exact literal segments)
local function match_path_template(template_path, actual_path)
  local t_norm = (template_path ~= "/" and template_path:gsub("/+$", "")) or "/"
  local a_norm = (actual_path ~= "/" and actual_path:gsub("/+$", "")) or "/"
  if t_norm == a_norm then
    return true, 1000
  end

  local t_segs = Utils.split(t_norm, "/")
  local a_segs = Utils.split(a_norm, "/")
  if #t_segs ~= #a_segs then
    return false, 0
  end

  local literals = 0
  for i = 1, #t_segs do
    local ts = t_segs[i]
    local as = a_segs[i]
    if ts == as then
      literals = literals + 2
    elseif ts:match("^{.+}$") and as ~= "" then
      literals = literals + 1
    else
      return false, 0
    end
  end

  return true, literals
end

--- Match an HTTP method + raw `.http` URL to an OpenAPI endpoint in `spec`.
---@param spec? NuntioOpenApiSpec
---@param method string
---@param raw_url string
---@return NuntioOpenApiEndpoint|nil
function M.match_request(spec, method, raw_url)
  if not spec or not spec.endpoints or not method or not raw_url then
    return nil
  end
  local want_method = method:upper()
  local path_direct = M.extract_url_path(raw_url, nil)
  local path_stripped = M.extract_url_path(raw_url, spec.base_path)

  local best = nil
  local best_score = -1

  for _, ep in ipairs(spec.endpoints) do
    if ep.method == want_method then
      local ok1, sc1 = match_path_template(ep.path, path_direct)
      if ok1 and sc1 > best_score then
        best = ep
        best_score = sc1
      end
      if path_stripped ~= path_direct then
        local ok2, sc2 = match_path_template(ep.path, path_stripped)
        if ok2 and sc2 > best_score then
          best = ep
          best_score = sc2
        end
      end
    end
  end

  return best
end

--- Format a concise human-readable type label for an OpenAPI schema (e.g. `string (uuid)`, `array<object>`).
---@param schema? table
---@return string
function M.describe_type(schema)
  if type(schema) ~= "table" then return "any" end
  local t = schema.type or "any"
  if t == "array" and type(schema.items) == "table" then
    return "array<" .. M.describe_type(schema.items) .. ">"
  end
  if schema.format and schema.format ~= "" then
    return t .. " (" .. schema.format .. ")"
  end
  if type(schema.enum) == "table" and #schema.enum > 0 then
    local vals = {}
    for i = 1, math.min(5, #schema.enum) do
      table.insert(vals, tostring(schema.enum[i]))
    end
    local suffix = #schema.enum > 5 and ", …" or ""
    return t .. " [" .. table.concat(vals, " | ") .. suffix .. "]"
  end
  return tostring(t)
end

--- Build rich Markdown hover documentation for an OpenAPI endpoint.
---@param ep NuntioOpenApiEndpoint
---@return string
function M.format_endpoint_markdown(ep)
  local lines = {}
  local title = string.format("### `%s %s`", ep.method, ep.path)
  if ep.deprecated then
    title = title .. " *(DEPRECATED)*"
  end
  table.insert(lines, title)

  if ep.summary and ep.summary ~= "" then
    table.insert(lines, "**" .. ep.summary .. "**")
  end
  if ep.description and ep.description ~= "" and ep.description ~= ep.summary then
    table.insert(lines, "")
    table.insert(lines, ep.description)
  end

  local meta = {}
  if ep.tags and #ep.tags > 0 then
    table.insert(meta, "**Tags**: `" .. table.concat(ep.tags, "`, `") .. "`")
  end
  if ep.spec_title and ep.spec_title ~= "" then
    table.insert(meta, "**Spec**: " .. ep.spec_title)
  end
  if #meta > 0 then
    table.insert(lines, "")
    table.insert(lines, table.concat(meta, " · "))
  end

  if ep.parameters and #ep.parameters > 0 then
    table.insert(lines, "")
    table.insert(lines, "#### Parameters")
    for _, p in ipairs(ep.parameters) do
      local req = p.required and " *(required)*" or ""
      local desc = (p.description and p.description ~= "") and (" — " .. p.description) or ""
      table.insert(lines, string.format("- `%s` (`%s`, `%s`)%s%s", p.name, p.in_loc, M.describe_type(p.schema), req, desc))
    end
  end

  if ep.request_body and ep.request_body.schema then
    table.insert(lines, "")
    table.insert(lines, string.format("#### Request Body (`%s`)", ep.request_body.content_type))
    local props = ep.request_body.schema.properties
    if type(props) == "table" and next(props) ~= nil then
      local req_set = {}
      for _, r in ipairs(ep.request_body.schema.required or {}) do req_set[r] = true end
      local keys = vim.tbl_keys(props)
      table.sort(keys)
      for i = 1, math.min(12, #keys) do
        local k = keys[i]
        local prop = props[k]
        local req = req_set[k] and " *(required)*" or ""
        local desc = (prop.description and prop.description ~= "") and (" — " .. prop.description) or ""
        table.insert(lines, string.format("- `%s`: `%s`%s%s", k, M.describe_type(prop), req, desc))
      end
      if #keys > 12 then
        table.insert(lines, string.format("- *… and %d more fields*", #keys - 12))
      end
    end
  end

  if ep.responses and next(ep.responses) ~= nil then
    table.insert(lines, "")
    table.insert(lines, "#### Responses")
    local codes = vim.tbl_keys(ep.responses)
    table.sort(codes)
    for _, code in ipairs(codes) do
      local r = ep.responses[code]
      table.insert(lines, string.format("- `%s`: %s", code, r.description ~= "" and r.description or "(no description)"))
    end
  end

  return table.concat(lines, "\n")
end

--- Validate a request block's parameters and JSON body against its matched OpenAPI endpoint.
--- Safely skips unresolved `{{template}}` placeholders so there are zero false positives.
---@param ep NuntioOpenApiEndpoint
---@param block NuntioBlock
---@param lines string[]
---@return { lnum: integer, col: integer, end_col: integer, severity: integer, message: string }[]
function M.validate_block(ep, block, lines)
  local issues = {}
  if not ep or not block then return issues end

  local req_lnum = (block.icon_line or block.start_line or 1) - 1
  local req_line = lines[req_lnum + 1] or ""

  -- 1. Deprecated endpoint notice
  if ep.deprecated then
    table.insert(issues, {
      lnum = req_lnum,
      col = 0,
      end_col = #req_line,
      severity = vim.diagnostic.severity.HINT,
      message = string.format("OpenAPI: endpoint `%s %s` is marked deprecated", ep.method, ep.path),
    })
  end

  -- 2. Required query & header parameters
  local query_str = (block.url or ""):match("%?(.+)$") or ""
  local query_has_var = query_str:find("{{", 1, true) ~= nil
  local present_query = {}
  for pair in query_str:gmatch("[^&]+") do
    local qk = pair:match("^([^=]+)")
    if qk then present_query[qk] = true end
  end

  local present_headers = {}
  for k in pairs(block.headers or {}) do
    present_headers[k:lower()] = true
  end

  for _, p in ipairs(ep.parameters or {}) do
    if p.required then
      if p.in_loc == "query" and not present_query[p.name] and not query_has_var then
        table.insert(issues, {
          lnum = req_lnum,
          col = 0,
          end_col = #req_line,
          severity = vim.diagnostic.severity.WARN,
          message = string.format("OpenAPI: missing required query parameter '%s'", p.name),
        })
      elseif p.in_loc == "header" and not present_headers[p.name:lower()] then
        table.insert(issues, {
          lnum = req_lnum,
          col = 0,
          end_col = #req_line,
          severity = vim.diagnostic.severity.WARN,
          message = string.format("OpenAPI: missing required header '%s'", p.name),
        })
      end
    end
  end

  -- 3. JSON request body schema validation (missing required fields, enum & type checks)
  if ep.request_body and ep.request_body.schema and block.body and block.body ~= "" then
    local sch = ep.request_body.schema
    if (sch.type == "object" or type(sch.properties) == "table") and Utils.trim(block.body):sub(1, 1) == "{" then
      -- Replace {{var}} templates outside quotes with a harmless sentinel string so vim.json.decode works safely,
      -- while recording which keys held template variables so we skip type/enum checks on them!
      local body_text = block.body
      local safe_json = body_text:gsub('([^"])({{[^{}]+}})', '%1"__NUNTIO_TPL__%2"')
      local ok, decoded = pcall(vim.json.decode, safe_json)
      if ok and type(decoded) == "table" then
        -- Helper to locate a JSON key line inside this block
        local function find_key_line(key_name)
          local pat = '"' .. vim.pesc(key_name) .. '"%s*:'
          for row_1 = (block.icon_line or block.start_line), (block.end_line or #lines) do
            local l = lines[row_1] or ""
            local s, e = l:find(pat)
            if s then
              return row_1 - 1, s - 1, e
            end
          end
          return req_lnum, 0, #req_line
        end

        -- Missing required fields
        if type(sch.required) == "table" then
          for _, req_key in ipairs(sch.required) do
            if decoded[req_key] == nil then
              table.insert(issues, {
                lnum = req_lnum,
                col = 0,
                end_col = #req_line,
                severity = vim.diagnostic.severity.WARN,
                message = string.format("OpenAPI: missing required JSON body field '%s'", req_key),
              })
            end
          end
        end

        -- Type & enum checks on concrete (non-template) fields
        local props = sch.properties or {}
        for k, v in pairs(decoded) do
          local prop = props[k]
          if prop and v ~= vim.NIL then
            local is_tpl = type(v) == "string" and (v:find("{{", 1, true) ~= nil or v:find("__NUNTIO_TPL__", 1, true) ~= nil)
            if not is_tpl then
              local expected_t = prop.type
              local actual_t = type(v)
              local type_ok = true
              if expected_t == "string" then
                type_ok = (actual_t == "string")
              elseif expected_t == "number" then
                type_ok = (actual_t == "number")
              elseif expected_t == "integer" then
                type_ok = (actual_t == "number" and math.floor(v) == v)
              elseif expected_t == "boolean" then
                type_ok = (actual_t == "boolean")
              elseif expected_t == "array" then
                type_ok = (actual_t == "table" and (vim.islist and vim.islist(v) or #v > 0 or next(v) == nil))
              elseif expected_t == "object" then
                type_ok = (actual_t == "table")
              end

              if not type_ok then
                local kl, kc, ke = find_key_line(k)
                table.insert(issues, {
                  lnum = kl,
                  col = kc,
                  end_col = ke,
                  severity = vim.diagnostic.severity.WARN,
                  message = string.format("OpenAPI: field '%s' expects type '%s' (got %s)", k, tostring(expected_t), actual_t),
                })
              elseif type(prop.enum) == "table" and #prop.enum > 0 then
                local in_enum = false
                for _, ev in ipairs(prop.enum) do
                  if ev == v then
                    in_enum = true
                    break
                  end
                end
                if not in_enum then
                  local kl, kc, ke = find_key_line(k)
                  local allowed = {}
                  for _, ev in ipairs(prop.enum) do table.insert(allowed, tostring(ev)) end
                  table.insert(issues, {
                    lnum = kl,
                    col = kc,
                    end_col = ke,
                    severity = vim.diagnostic.severity.WARN,
                    message = string.format("OpenAPI: field '%s' value '%s' is not in enum [%s]", k, tostring(v), table.concat(allowed, ", ")),
                  })
                end
              end
            end
          end
        end
      end
    end
  end

  return issues
end

return M
