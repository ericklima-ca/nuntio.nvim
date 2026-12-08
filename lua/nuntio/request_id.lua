local Format = require("nuntio.ui.format")
local Utils = require("nuntio.utils")
local RequestIndex = require("nuntio.parser.request_index")

local M = {}

---@class NuntioRequestRef
---@field source_key string Stable source identity ("file:/abs/path" or "buf:<nr>")
---@field bufnr integer Originating buffer number
---@field filepath string Normalized file path ("" for unsaved buffers)
---@field rel_path string Display path relative to cwd (or "[unnamed]")
---@field name? string Effective block name (explicit_name or heading)
---@field explicit_name? string Explicit `# @name` value, if any
---@field heading? string `###` heading label, if any
---@field display_name? string Preferred human-readable title
---@field method string Uppercase HTTP method
---@field raw_url string Raw un-interpolated URL template from block
---@field url? string Final resolved URL (populated at execution time)
---@field sanitized_url? string Sanitized final URL for safe display
---@field fingerprint string Content fingerprint (method + raw url + sorted headers + raw body/file)
---@field semantic_fingerprint? string Content and block-local variable identity for dependency lookup
---@field semantic_conflicting? boolean Effective name was ambiguous at execution time
---@field ordinal integer 1-based index among runnable blocks in source
---@field same_fp_index integer 1-based occurrence index among identical (name, fingerprint) blocks
---@field same_name_count integer Number of blocks sharing explicit_name (or heading) in source
---@field start_line integer
---@field end_line integer
---@field icon_line integer

--- Compute stable source identity for a buffer.
--- Saved buffers use their normalized absolute path so identity survives buffer close/reopen.
--- Unsaved buffers fall back to buffer number for the current session.
---@param bufnr? integer
---@return string source_key, string filepath, string rel_path
function M.source_for_buffer(bufnr)
  bufnr = bufnr or 0
  local name = ""
  if bufnr == 0 then
    bufnr = vim.api.nvim_get_current_buf()
  end
  if vim.api.nvim_buf_is_valid(bufnr) then
    name = vim.api.nvim_buf_get_name(bufnr)
  end

  if name and name ~= "" and not name:match("^nuntio://") then
    local full = vim.fs.normalize(vim.fn.fnamemodify(name, ":p"))
    local rel = vim.fn.fnamemodify(full, ":.")
    return "file:" .. full, full, rel
  end

  return "buf:" .. tostring(bufnr), "", "[unnamed]"
end

--- Compute a deterministic content fingerprint from a raw NuntioBlock.
--- Uses raw (pre-interpolation) definitions so dynamic variables like {{$uuid}}
--- and line-number shifts do not invalidate request identity, while repeated URLs
--- with different headers or bodies receive distinct fingerprints.
---@param block NuntioBlock
---@return string
function M.fingerprint(block)
  local parts = {
    "M:" .. (block.method or "GET"):upper(),
    "U:" .. Utils.trim(block.url or ""),
  }

  local header_pairs = {}
  if block.headers_list and #block.headers_list > 0 then
    for _, h in ipairs(block.headers_list) do
      table.insert(header_pairs, (h.name or ""):lower() .. ":" .. Utils.trim(h.value or ""))
    end
  elseif block.headers then
    for k, v in pairs(block.headers) do
      table.insert(header_pairs, tostring(k):lower() .. ":" .. Utils.trim(tostring(v)))
    end
  end
  table.sort(header_pairs)
  for _, hp in ipairs(header_pairs) do
    table.insert(parts, "H:" .. hp)
  end

  if block.body_file and block.body_file ~= "" then
    table.insert(parts, "F:" .. Utils.trim(block.body_file))
  end

  local body = Utils.trim(block.body or "")
  if body ~= "" then
    table.insert(parts, "B:" .. body)
  end

  local payload = table.concat(parts, "\n")
  return vim.fn.sha256(payload):sub(1, 16)
end

local function semantic_fingerprint(block, fingerprint)
  local vars = {}
  for key, value in pairs(block.variables or {}) do
    vars[#vars + 1] = { key = tostring(key), value = tostring(value) }
  end
  table.sort(vars, function(a, b) return a.key < b.key end)
  return vim.fn.sha256(vim.json.encode({ fingerprint, vars }))
end

--- Build a NuntioRequestRef for `block` within `bufnr` and its sibling `all_blocks`.
---@param block NuntioBlock
---@param bufnr? integer
---@param all_blocks? NuntioBlock[]
---@param resolved_url? string
---@param source_context? { source_key: string, filepath: string, rel_path: string }
---@return NuntioRequestRef
function M.from_block(block, bufnr, all_blocks, resolved_url, source_context)
  local source_key, filepath, rel_path
  if source_context then
    source_key, filepath, rel_path = source_context.source_key, source_context.filepath, source_context.rel_path
  else
    source_key, filepath, rel_path = M.source_for_buffer(bufnr)
  end
  local fp = M.fingerprint(block)

  local ordinal = 1
  local same_fp_index = 1
  local same_name_count = 0
  local explicit = block.explicit_name
  local heading = block.heading
  local effective_name = block.name
  local conflicting = false
  if all_blocks and effective_name and effective_name ~= "" then
    local index = RequestIndex.build(all_blocks)
    conflicting = RequestIndex.resolve(index, effective_name).status == "ambiguous"
  end

  if all_blocks and #all_blocks > 0 then
    local seen_fp = 0
    for idx, b in ipairs(all_blocks) do
      local is_self = (b == block) or (b.start_line == block.start_line and b.end_line == block.end_line)
      local b_fp = M.fingerprint(b)
      if b_fp == fp and (b.name or "") == (effective_name or "") then
        seen_fp = seen_fp + 1
        if is_self then
          same_fp_index = seen_fp
        end
      end
      if is_self then
        ordinal = idx
      end
      if explicit and explicit ~= "" and b.explicit_name == explicit then
        same_name_count = same_name_count + 1
      elseif (not explicit or explicit == "") and effective_name and effective_name ~= "" and b.name == effective_name then
        same_name_count = same_name_count + 1
      end
    end
  else
    if effective_name and effective_name ~= "" then
      same_name_count = 1
    end
  end

  local display_name = nil
  if heading and heading ~= "" then
    display_name = heading
  elseif explicit and explicit ~= "" then
    display_name = explicit
  elseif effective_name and effective_name ~= "" then
    display_name = effective_name
  end

  local final_url = resolved_url or block.url or ""

  return {
    source_key = source_key,
    bufnr = (bufnr == 0 or not bufnr) and vim.api.nvim_get_current_buf() or bufnr,
    filepath = filepath,
    rel_path = rel_path,
    name = effective_name,
    explicit_name = explicit,
    heading = heading,
    display_name = display_name,
    method = (block.method or "GET"):upper(),
    raw_url = Utils.trim(block.url or ""),
    url = final_url,
    sanitized_url = Format.sanitize_url(final_url),
    fingerprint = fp,
    semantic_fingerprint = semantic_fingerprint(block, fp),
    semantic_conflicting = conflicting,
    ordinal = ordinal,
    same_fp_index = same_fp_index,
    same_name_count = same_name_count,
    start_line = block.start_line or 1,
    end_line = block.end_line or (block.start_line or 1),
    icon_line = block.icon_line or (block.start_line or 1),
  }
end

--- Check whether two request refs belong to the same document source.
--- Handles buffers saved to disk after an earlier execution.
---@param a NuntioRequestRef
---@param b NuntioRequestRef
---@return boolean
function M.same_source(a, b)
  if not a or not b then return false end
  if a.source_key == b.source_key then
    return true
  end

  -- If an earlier execution happened while buffer was unsaved ("buf:<nr>") and
  -- the same buffer is still open with a filepath now, match by bufnr.
  if a.bufnr and b.bufnr and a.bufnr == b.bufnr and a.bufnr > 0 then
    if a.source_key:match("^buf:") or b.source_key:match("^buf:") then
      return true
    end
  end
  return false
end

--- Compare stable declaration identity for semantic response lookups.
--- Unlike historical navigation, this never falls back to names, content alone,
--- or overlapping line ranges.
---@param target NuntioRequestRef
---@param previous NuntioRequestRef
---@return boolean
function M.same_semantic_identity(target, previous)
  return target ~= nil
    and previous ~= nil
    and M.same_source(target, previous)
    and target.start_line == previous.start_line
    and not target.semantic_conflicting
    and not previous.semantic_conflicting
    and target.semantic_fingerprint ~= nil
    and target.semantic_fingerprint == previous.semantic_fingerprint
    and (target.name or "") == (previous.name or "")
    and (target.explicit_name or "") == (previous.explicit_name or "")
    and ((target.explicit_name or "") ~= "" or (target.heading or "") == (previous.heading or ""))
end

--- Resolve the newest eligible execution of the exact current declaration.
--- Interrupted streams remain in history but cannot supply request dependencies.
---@param target NuntioRequestRef
---@param history NuntioStoredResponse[]
---@return NuntioStoredResponse|nil resp
---@return { status: "matched"|"none"|"ambiguous", candidates?: NuntioStoredResponse[] }
function M.match_semantic_history(target, history)
  local matches = {}
  for i = #(history or {}), 1, -1 do
    local response = history[i]
    if (not response.stream or response.stream.state == "closed")
      and response.request_ref and M.same_semantic_identity(target, response.request_ref)
    then
      table.insert(matches, response)
    end
  end

  if #matches == 0 then return nil, { status = "none" } end

  local identity = matches[1].request_ref
  for _, response in ipairs(matches) do
    if not M.same_semantic_identity(identity, response.request_ref) then
      return nil, { status = "ambiguous", candidates = matches }
    end
  end
  return matches[1], { status = "matched" }
end

--- Check if two line ranges overlap.
---@param a_start integer
---@param a_end integer
---@param b_start integer
---@param b_end integer
---@return boolean
local function ranges_overlap(a_start, a_end, b_start, b_end)
  return a_start <= b_end and b_start <= a_end
end

--- Collect unique request signatures among a set of candidate responses.
---@param candidates NuntioStoredResponse[]
---@return integer distinct_count
local function count_distinct_identities(candidates)
  local seen = {}
  local count = 0
  for _, r in ipairs(candidates) do
    local ref = r.request_ref
    local key = ref
      and string.format("%s|%s|%d", ref.fingerprint or "", ref.name or "", ref.same_fp_index or 1)
      or (r.id or "")
    if not seen[key] then
      seen[key] = true
      count = count + 1
    end
  end
  return count
end

--- Match a target NuntioRequestRef against response history using tiered,
--- ambiguity-safe resolution. Never triggers HTTP execution.
---
--- Tiers:
---   1. Exact match: same source + fingerprint + name + duplicate index.
---   2. Unique explicit `# @name` in same source (survives editing URL/headers/body).
---   3. Unique fingerprint in same source (survives renaming heading or moving block).
---   4. Unambiguous overlapping line range with same method in same source (survives
---      small edits to anonymous requests).
---
--- When multiple distinct request identities match ambiguously, returns nil with
--- `meta.status = "ambiguous"` and `meta.candidates` rather than silently guessing.
---@param target NuntioRequestRef
---@param history NuntioStoredResponse[]
---@param all_blocks? NuntioBlock[]
---@return NuntioStoredResponse|nil resp
---@return { status: "matched"|"none"|"ambiguous", tier?: string, candidates?: NuntioStoredResponse[], reason?: string } meta
function M.match_history(target, history, all_blocks)
  if not target or not history or #history == 0 then
    return nil, { status = "none" }
  end

  -- Gather responses belonging to the same source, newest first
  local source_resps = {}
  for i = #history, 1, -1 do
    local r = history[i]
    if r.request_ref and M.same_source(target, r.request_ref) then
      table.insert(source_resps, r)
    end
  end

  if #source_resps == 0 then
    return nil, { status = "none" }
  end

  -- Count how many blocks in the current document share target's fingerprint
  local same_fp_in_doc = 0
  if all_blocks then
    for _, b in ipairs(all_blocks) do
      if M.fingerprint(b) == target.fingerprint then
        same_fp_in_doc = same_fp_in_doc + 1
      end
    end
  end

  -- Tier 1: Exact match (same source + fingerprint + name + occurrence index)
  for _, r in ipairs(source_resps) do
    local ref = r.request_ref
    if ref.fingerprint == target.fingerprint
      and (ref.name or "") == (target.name or "")
      and (ref.same_fp_index or 1) == (target.same_fp_index or 1)
    then
      return r, { status = "matched", tier = "exact" }
    end
  end

  -- Check duplicate `# @name` ambiguity before Tier 2
  if target.explicit_name and target.explicit_name ~= "" then
    local name_matches = {}
    for _, r in ipairs(source_resps) do
      local ref = r.request_ref
      if ref.explicit_name == target.explicit_name or ref.name == target.explicit_name then
        table.insert(name_matches, r)
      end
    end

    if #name_matches > 0 then
      if (target.same_name_count or 1) > 1 then
        -- Multiple blocks share this # @name in the document; only unambiguous if
        -- exactly one executed identity matches our line range.
        local overlap = {}
        for _, r in ipairs(name_matches) do
          local ref = r.request_ref
          if ranges_overlap(target.start_line, target.end_line, ref.start_line, ref.end_line) then
            table.insert(overlap, r)
          end
        end
        if #overlap > 0 and count_distinct_identities(overlap) == 1 then
          return overlap[1], { status = "matched", tier = "name_position" }
        end
        return nil, {
          status = "ambiguous",
          candidates = name_matches,
          reason = string.format("multiple requests share name '%s'", target.explicit_name),
        }
      end

      -- Unique # @name in current document: survives edits to URL/headers/body
      if count_distinct_identities(name_matches) == 1 then
        return name_matches[1], { status = "matched", tier = "explicit_name" }
      end
      -- Even if the user edited the single named request across executions, all
      -- executions of that unique name belong to this block!
      -- Only flag ambiguous if earlier executions had same_name_count > 1.
      local had_duplicates = false
      for _, r in ipairs(name_matches) do
        if (r.request_ref.same_name_count or 1) > 1 then
          had_duplicates = true
          break
        end
      end
      if not had_duplicates then
        return name_matches[1], { status = "matched", tier = "explicit_name" }
      end
      return nil, {
        status = "ambiguous",
        candidates = name_matches,
        reason = string.format("multiple distinct executions share name '%s'", target.explicit_name),
      }
    end
  end

  -- Tier 3: Unique fingerprint match (survives heading rename or block move)
  local fp_matches = {}
  for _, r in ipairs(source_resps) do
    if r.request_ref.fingerprint == target.fingerprint then
      table.insert(fp_matches, r)
    end
  end
  if #fp_matches > 0 then
    if same_fp_in_doc <= 1 then
      return fp_matches[1], { status = "matched", tier = "fingerprint" }
    end
    -- Multiple identical blocks in the document: disambiguate by line overlap
    local overlap = {}
    for _, r in ipairs(fp_matches) do
      local ref = r.request_ref
      if ranges_overlap(target.start_line, target.end_line, ref.start_line, ref.end_line) then
        table.insert(overlap, r)
      end
    end
    if #overlap > 0 and count_distinct_identities(overlap) == 1 then
      return overlap[1], { status = "matched", tier = "fingerprint_position" }
    end
    return nil, {
      status = "ambiguous",
      candidates = fp_matches,
      reason = "multiple identical requests exist in this document",
    }
  end

  -- Tier 4: Unique heading match within same source (survives editing URL/body of a titled block)
  if target.heading and target.heading ~= "" then
    local heading_matches = {}
    for _, r in ipairs(source_resps) do
      if r.request_ref.heading == target.heading then
        table.insert(heading_matches, r)
      end
    end
    if #heading_matches > 0 then
      if (target.same_name_count or 1) <= 1 then
        return heading_matches[1], { status = "matched", tier = "heading" }
      end
      return nil, {
        status = "ambiguous",
        candidates = heading_matches,
        reason = string.format("multiple requests share heading '%s'", target.heading),
      }
    end
  end

  -- Tier 5: Unambiguous edited anonymous block at overlapping lines with same method
  local claimed_fps = {}
  if all_blocks then
    for _, b in ipairs(all_blocks) do
      if not (b.start_line == target.start_line and b.end_line == target.end_line) then
        claimed_fps[M.fingerprint(b)] = true
      end
    end
  end

  local pos_matches = {}
  for _, r in ipairs(source_resps) do
    local ref = r.request_ref
    if ref.method == target.method
      and not claimed_fps[ref.fingerprint]
      and ranges_overlap(target.start_line, target.end_line, ref.start_line, ref.end_line)
    then
      table.insert(pos_matches, r)
    end
  end

  if #pos_matches > 0 then
    if count_distinct_identities(pos_matches) == 1 then
      return pos_matches[1], { status = "matched", tier = "position" }
    end
    return nil, {
      status = "ambiguous",
      candidates = pos_matches,
      reason = "multiple previous responses overlap this request location",
    }
  end

  return nil, { status = "none" }
end

--- Collect all historical responses associated with a target request (newest first).
---@param target NuntioRequestRef
---@param history NuntioStoredResponse[]
---@return NuntioStoredResponse[]
function M.filter_history(target, history)
  local matches = {}
  if not target or not history then return matches end

  for i = #history, 1, -1 do
    local r = history[i]
    local ref = r.request_ref
    if ref and M.same_source(target, ref) then
      local same_fp = (ref.fingerprint == target.fingerprint and (ref.same_fp_index or 1) == (target.same_fp_index or 1))
      local same_explicit = (target.explicit_name and target.explicit_name ~= "" and ref.explicit_name == target.explicit_name and (target.same_name_count or 1) <= 1)
      local same_heading = (target.heading and target.heading ~= "" and ref.heading == target.heading and (target.same_name_count or 1) <= 1)
      if same_fp or same_explicit or same_heading then
        table.insert(matches, r)
      end
    end
  end

  return matches
end

return M
