local Assertions = require("nuntio.assertions")
local Format = require("nuntio.ui.format")
local JsonCursor = require("nuntio.parser.json_cursor")
local SourceEdit = require("nuntio.source_edit")
local Utils = require("nuntio.utils")

local M = {}

---@class NuntioAssertionSuggestion
---@field expr string Assertion expression without `# @assert ` prefix
---@field directive string Full `# @assert ...` directive line
---@field category "status"|"header"|"structure"|"value"|"performance"
---@field selected boolean Default checked state
---@field reason string Human-readable rationale shown in selector UI
---@field already_exists boolean True when the originating request already contains this assertion

--- Patterns identifying sensitive fields whose literal values must NEVER appear in generated assertions.
local SENSITIVE_KEY_PATTERNS = {
  "token",
  "secret",
  "password",
  "passwd",
  "pwd",
  "api_?key",
  "private_?key",
  "access_?key",
  "client_?secret",
  "authorization",
  "auth_?header",
  "cookie",
  "session",
  "jwt",
  "bearer",
  "credential",
  "signature",
  "csrf",
  "otp",
  "pin",
}

--- Patterns identifying volatile/ephemeral keys whose exact values change across executions.
local VOLATILE_KEY_PATTERNS = {
  "timestamp",
  "created_?at",
  "updated_?at",
  "deleted_?at",
  "modified_?at",
  "expires?_?at",
  "issued_?at",
  "last_?seen",
  "last_?login",
  "date$",
  "^date_",
  "_date$",
  "time$",
  "^time_",
  "ttl",
  "nonce",
  "etag",
  "request_?id",
  "trace_?id",
  "span_?id",
  "correlation_?id",
  "transaction_?id",
  "cursor",
  "next_?page_?token",
  "uuid",
  "guid",
  "hash",
  "checksum",
  "digest",
}

--- Keys that commonly hold stable semantic status/flag values (safe for default `==` value assertions).
local STABLE_FLAG_KEYS = {
  ok = true,
  success = true,
  status = true,
  state = true,
  type = true,
  kind = true,
  currency = true,
  version = true,
  healthy = true,
  valid = true,
}

--- Check whether a field name looks sensitive (tokens, passwords, secrets).
---@param key? string
---@return boolean
function M.is_sensitive_key(key)
  if not key or key == "" then return false end
  local low = key:lower()
  for _, pat in ipairs(SENSITIVE_KEY_PATTERNS) do
    if low:find(pat) then
      return true
    end
  end
  return false
end

--- Check whether a field name looks volatile (timestamps, request IDs, nonces, cursors).
---@param key? string
---@return boolean
function M.is_volatile_key(key)
  if not key or key == "" then return false end
  local low = key:lower()
  if M.is_sensitive_key(low) then
    return true
  end
  for _, pat in ipairs(VOLATILE_KEY_PATTERNS) do
    if low:find(pat) then
      return true
    end
  end
  return false
end

--- Inspect a JSON scalar value to detect volatile patterns (UUIDs, ISO dates, Unix timestamps, JWTs, hashes).
---@param node NuntioJsonNode
---@return boolean is_volatile, string|nil kind_label
function M.classify_value_volatility(node)
  if not node then return false, nil end

  if node.kind == "string" then
    local v = tostring(node.value or "")
    -- JWT (header.payload.signature)
    if v:match("^eyJ[%w_%-]+%.eyJ[%w_%-]+%.[%w_%-]+$") then
      return true, "JWT"
    end
    -- UUID v1-v5
    if v:match("^%x%x%x%x%x%x%x%x%-%x%x%x%x%-%x%x%x%x%-%x%x%x%x%-%x%x%x%x%x%x%x%x%x%x%x%x$") then
      return true, "UUID"
    end
    -- ISO-8601 date/time
    if v:match("^%d%d%d%d%-%d%d%-%d%d[T ]%d%d:%d%d") then
      return true, "timestamp"
    end
    -- High-entropy hex hash (>= 32 hex chars)
    if #v >= 32 and v:match("^%x+$") then
      return true, "hash"
    end
    -- Very long strings or multi-line strings aren't good exact-equality assertions
    if #v > 64 or v:find("\n", 1, true) then
      return true, "long text"
    end
  elseif node.kind == "number" then
    local raw = node.raw or ""
    -- 10-digit Unix seconds (2017..2099) or 13-digit Unix milliseconds
    if raw:match("^1[5-9]%d%d%d%d%d%d%d%d$") or raw:match("^1[5-9]%d%d%d%d%d%d%d%d%d%d%d$") then
      return true, "epoch timestamp"
    end
  end

  return false, nil
end

--- Compute a human-friendly, conservative rounded latency threshold in ms for opt-in performance assertions.
---@param observed_ms? number
---@return integer
function M.suggest_duration_threshold(observed_ms)
  local ms = tonumber(observed_ms) or 0
  if ms <= 0 then return 1000 end
  local target = ms * 2.5
  local buckets = { 200, 500, 1000, 1500, 2000, 3000, 5000, 10000, 15000, 30000 }
  for _, b in ipairs(buckets) do
    if target <= b then
      return b
    end
  end
  return math.ceil(target / 10000) * 10000
end

--- Extract base Content-Type media type without `; charset=...` parameters.
---@param headers? table<string, string>
---@return string|nil
local function extract_base_content_type(headers)
  if not headers then return nil end
  for k, v in pairs(headers) do
    if k:lower() == "content-type" and type(v) == "string" and v ~= "" then
      local base = Utils.trim(v:gsub(";.*$", ""))
      if base ~= "" then
        return base
      end
    end
  end
  return nil
end

--- Format a scalar JSON node as a valid `# @assert` right-hand literal.
---@param node NuntioJsonNode
---@return string|nil
local function format_assert_literal(node)
  if node.kind == "string" then
    local val = tostring(node.value or "")
    if val:find("\n", 1, true) or #val > 64 then
      return nil
    end
    if not val:find('"', 1, true) then
      return '"' .. val .. '"'
    elseif not val:find("'", 1, true) then
      return "'" .. val .. "'"
    end
    return nil
  elseif node.kind == "number" or node.kind == "boolean" then
    return node.raw
  elseif node.kind == "null" then
    return "null"
  end
  return nil
end

--- Generate smart, deduplicated `# @assert` suggestions from a stored response.
---@param resp NuntioStoredResponse
---@param opts? { max_suggestions?: integer, existing_directives?: table<string, boolean> }
---@return NuntioAssertionSuggestion[]
function M.generate(resp, opts)
  opts = opts or {}
  local max_suggestions = opts.max_suggestions or 24
  local existing = opts.existing_directives

  -- Automatically check originating block for existing assertions if not passed in
  if not existing then
    local _, block, lines = SourceEdit.locate_block_for_response(resp)
    existing = SourceEdit.get_block_directive_set(lines, block)
  end

  local suggestions = {}
  local seen_expr = {}

  local function add(expr, category, selected, reason)
    if #suggestions >= max_suggestions then return end
    if not expr or expr == "" or seen_expr[expr] then return end
    -- Guarantee every generated assertion parses cleanly with Assertions.parse
    local parsed = Assertions.parse(expr)
    if not parsed then return end

    seen_expr[expr] = true
    local directive = "# @assert " .. expr
    local norm = directive:gsub("%s+", " ")
    local dup = existing[norm] == true
    table.insert(suggestions, {
      expr = expr,
      directive = directive,
      category = category,
      selected = (not dup) and selected or false,
      reason = dup and "already in request" or reason,
      already_exists = dup,
    })
  end

  -- 1. HTTP Status assertion
  if resp.status and tonumber(resp.status) and tonumber(resp.status) > 0 then
    add(string.format("status == %d", tonumber(resp.status)), "status", true, "HTTP status")
  end

  -- 2. Content-Type header assertion (base media type without charset noise)
  local ct = extract_base_content_type(resp.headers)
  if ct then
    add(string.format("header Content-Type contains %s", ct), "header", true, "media type")
  end

  -- 3. JSON body structural & safe value assertions
  local raw_body = resp.raw_body or resp.body or ""
  if raw_body ~= "" then
    local tree = JsonCursor.parse_tree(raw_body)
    if tree then
      local structural_budget = 10
      local value_budget = 6
      local structural_added = 0
      local value_added = 0

      local function consider_leaf_or_field(node, default_select_struct)
        if not node or not node.path or node.path == "$" or node.path:find("%s") then
          return
        end

        local key = node.key or ""
        local sensitive = M.is_sensitive_key(key)
        local volatile_key = M.is_volatile_key(key)
        local volatile_val, val_label = M.classify_value_volatility(node)

        -- Structural existence assertion
        if structural_added < structural_budget then
          local reason = "stable field"
          if sensitive then
            reason = "sensitive field — existence only"
          elseif volatile_val then
            reason = "volatile (" .. val_label .. ") — existence only"
          elseif volatile_key then
            reason = "volatile field — existence only"
          end
          add(string.format("body %s exists", node.path), "structure", default_select_struct, reason)
          structural_added = structural_added + 1
        end

        -- Never emit literal value assertions for sensitive or volatile fields!
        if sensitive or volatile_key or volatile_val then
          return
        end

        -- Safe scalar value assertions
        if value_added < value_budget and (node.kind == "boolean" or node.kind == "string" or node.kind == "number") then
          local lit = format_assert_literal(node)
          if lit then
            local is_flag = STABLE_FLAG_KEYS[key:lower()] == true or node.kind == "boolean"
            local default_sel = is_flag and default_select_struct and (node.parent == tree)
            local reason = is_flag and "stable flag/status" or "exact value (opt-in)"
            add(string.format("body %s == %s", node.path, lit), "value", default_sel, reason)
            value_added = value_added + 1
          end
        end
      end

      --- Partition scalar child nodes so stable fields come before volatile/sensitive ones (preserving relative order).
      local function order_fields_stable_first(children)
        local stable, volatile = {}, {}
        for _, ch in ipairs(children or {}) do
          if ch.kind ~= "object" and ch.kind ~= "array" then
            local k = ch.key or ""
            local is_vol = M.is_volatile_key(k) or M.classify_value_volatility(ch)
            if is_vol then
              table.insert(volatile, ch)
            else
              table.insert(stable, ch)
            end
          end
        end
        for _, v in ipairs(volatile) do
          table.insert(stable, v)
        end
        return stable
      end

      if tree.kind == "object" then
        -- First pass: stable top-level keys, then representative array items, then nested objects (1 level)
        local arrays = {}
        local nested_objs = {}
        for _, child in ipairs(tree.children) do
          if child.kind == "array" then
            table.insert(arrays, child)
            if #child.children > 0 and not child.path:find("%s") then
              add(string.format("body %s exists", child.path), "structure", true, "collection present")
            end
          elseif child.kind == "object" then
            table.insert(nested_objs, child)
            if not child.path:find("%s") then
              add(string.format("body %s exists", child.path), "structure", true, "nested object")
            end
          end
        end
        for _, child in ipairs(order_fields_stable_first(tree.children)) do
          consider_leaf_or_field(child, structural_added < 5)
        end

        -- Inspect first element of top-level arrays (e.g. `$.items[0].id_material exists`), stable fields first
        for _, arr in ipairs(arrays) do
          local first = arr.children[1]
          if first then
            if first.kind == "object" then
              local count = 0
              for _, item_field in ipairs(order_fields_stable_first(first.children)) do
                if count >= 4 then break end
                consider_leaf_or_field(item_field, count < 3)
                count = count + 1
              end
            elseif not first.path:find("%s") then
              add(string.format("body %s exists", first.path), "structure", true, "non-empty array")
            end
          end
        end

        -- Inspect 1 level into top-level nested objects (e.g. `$.data.id exists`)
        for _, obj in ipairs(nested_objs) do
          local count = 0
          for _, sub in ipairs(obj.children) do
            if count >= 3 then break end
            if sub.kind == "array" and sub.children[1] and sub.children[1].kind == "object" then
              local ordered = order_fields_stable_first(sub.children[1].children)
              if ordered[1] then
                consider_leaf_or_field(ordered[1], true)
                count = count + 1
              end
            end
          end
          for _, sub in ipairs(order_fields_stable_first(obj.children)) do
            if count >= 3 then break end
            consider_leaf_or_field(sub, count < 2)
            count = count + 1
          end
        end
      elseif tree.kind == "array" then
        local first = tree.children[1]
        if first then
          if first.kind == "object" then
            local count = 0
            for _, item_field in ipairs(order_fields_stable_first(first.children)) do
              if count >= 5 then break end
              consider_leaf_or_field(item_field, count < 3)
              count = count + 1
            end
          else
            add("body $[0] exists", "structure", true, "non-empty array")
          end
        end
      end
    end
  end

  -- 4. Opt-in performance threshold (NEVER auto-selected from a single execution)
  if resp.time and tonumber(resp.time) and tonumber(resp.time) > 0 then
    local budget = M.suggest_duration_threshold(resp.time)
    add(
      string.format("duration < %d", budget),
      "performance",
      false,
      string.format("opt-in threshold (observed %s)", Format.format_duration(resp.time))
    )
  end

  return suggestions
end

return M
