local Config = require("nuntio.config")
local CurlImport = require("nuntio.parser.curl_import")
local Document = require("nuntio.parser.document")
local Format = require("nuntio.ui.format")
local Grpc = require("nuntio.grpc")
local Highlights = require("nuntio.ui.highlights")
local History = require("nuntio.ui.history")
local Keymaps = require("nuntio.ui.keymaps")
local RequestId = require("nuntio.request_id")
local Sensitive = require("nuntio.sensitive")
local Session = require("nuntio.ui.session")
local Store = require("nuntio.store")
local Utils = require("nuntio.utils")
local Winbar = require("nuntio.ui.winbar")

local M = {}

local tests_ns = vim.api.nvim_create_namespace("nuntio_tests")
local content_ns = vim.api.nvim_create_namespace("nuntio_view_content")
local header_ns = vim.api.nvim_create_namespace("nuntio_response_header")

--- Active embedded Tree-sitter highlighter & private LanguageTree per response buffer (for mixed-language All view)
---@type table<integer, { tree: any, hl: any }>
local embedded_ts = {}

--- Active JSON body region context for cursor-aware JSON Explorer (Body and All views)
---@type { buf: integer, view_id: string, body_start_row: integer, json_str: string, cache_key: string, resp: NuntioStoredResponse }|nil
local last_json_context = nil
---@type string|nil
local last_statusline_breadcrumb = nil

--- Filetypes eligible for embedded Tree-sitter / Vim syntax highlighting in the All view
local EMBEDDED_BODY_LANGS = {
  json = true,
  xml = true,
  html = true,
  javascript = true,
  css = true,
}

local resize_autocmd_registered = false
local deprecated_toggle_warned = false

--- Canonical view list and human metadata
local VIEW_META = {
  { id = "body", name = "body", label = "Body", desc = "Response payload" },
  { id = "headers", name = "headers", label = "Headers", desc = "Response headers" },
  { id = "headers_body", name = "all", label = "All", desc = "Headers and body combined" },
  { id = "chain", name = "chain", label = "Chain", desc = "Request chain execution timeline" },
  { id = "tests", name = "tests", label = "Tests", desc = "Assertion results" },
  { id = "stats", name = "stats", label = "Stats", desc = "Timings and payload statistics" },
  { id = "verbose", name = "raw", label = "Raw", desc = "Raw cURL exchange trace" },
}

--- Check whether a response has chain data or exported variables
---@param resp? NuntioStoredResponse
---@return boolean
local function has_chain_data(resp)
  if not resp then return false end
  local has_chain = resp.chain and resp.chain.total and resp.chain.total > 1
  local has_exports = resp.exported_vars and next(resp.exported_vars) ~= nil
  return (has_chain or has_exports) == true
end

--- Check whether a response has assertion results
---@param resp? NuntioStoredResponse
---@return boolean
local function has_tests_data(resp)
  return resp ~= nil and resp.assertions ~= nil and resp.assertions.total > 0
end

--- Notify document decorations that the displayed response may have changed
local function notify_document_markers()
  local ok, Dividers = pcall(require, "nuntio.ui.dividers")
  if ok and Dividers.refresh_displayed then
    Dividers.refresh_displayed()
  end
end

--- Infer filetype from Content-Type header or body structure
---@param headers table<string, string>
---@param body string
---@return string
local function detect_filetype(headers, body)
  local ct = nil
  for k, v in pairs(headers or {}) do
    if k:lower() == "content-type" then
      ct = v:lower()
      break
    end
  end

  if ct then
    if ct:match("application/json") or ct:match("%+json") then
      return "json"
    elseif ct:match("text/html") then
      return "html"
    elseif ct:match("xml") then
      return "xml"
    elseif ct:match("javascript") then
      return "javascript"
    elseif ct:match("css") then
      return "css"
    end
  end

  local trimmed = Utils.trim(body)
  if (trimmed:sub(1, 1) == "{" and trimmed:sub(-1) == "}") or
     (trimmed:sub(1, 1) == "[" and trimmed:sub(-1) == "]") then
    return "json"
  elseif trimmed:sub(1, 1) == "<" and trimmed:sub(-1) == ">" then
    return "xml"
  end

  return "text"
end

--- Format JSON body losslessly (preserves key order, 64-bit integers, numeric forms, and escapes)
---@param body string
---@return string
local function format_body(body)
  if not body or body == "" then return "" end
  return Utils.format_json(body)
end

--- Detect the captured HTTP protocol version for a response without fabricating a default.
---@param resp NuntioStoredResponse
---@return string|nil
local function detect_http_version(resp)
  if not resp then return nil end
  if resp.http_version and resp.http_version ~= "" then
    return resp.http_version
  end
  if resp.raw_headers and resp.raw_headers ~= "" then
    local last_proto = nil
    for _, line in ipairs(Utils.split_lines(resp.raw_headers)) do
      local proto = line:match("^%s*(HTTP/[%d%.]+)%s+%d+")
      if proto then
        last_proto = proto
      end
    end
    if last_proto then
      return last_proto
    end
  end
  if resp.stats and resp.stats.http_version and resp.stats.http_version ~= "" and tostring(resp.stats.http_version) ~= "0" then
    local hv = tostring(resp.stats.http_version)
    return hv:match("^HTTP/") and hv or ("HTTP/" .. hv)
  end
  return nil
end

--- Extract final-response header lines (excluding HTTP status lines) from raw_headers or headers map.
---@param resp NuntioStoredResponse
---@return string[]
local function extract_final_header_lines(resp)
  local header_lines = {}
  if resp.raw_headers and resp.raw_headers ~= "" then
    local blocks = {}
    local cur = {}
    for _, raw_line in ipairs(Utils.split_lines(resp.raw_headers)) do
      local trimmed = Utils.trim(raw_line)
      if trimmed == "" then
        if #cur > 0 then
          table.insert(blocks, cur)
          cur = {}
        end
      else
        table.insert(cur, raw_line)
      end
    end
    if #cur > 0 then
      table.insert(blocks, cur)
    end

    local last_block = blocks[#blocks] or {}
    for _, line in ipairs(last_block) do
      if not line:match("^%s*HTTP/[%d%.]+") then
        table.insert(header_lines, line)
      end
    end
  end

  if #header_lines == 0 and resp.headers and next(resp.headers) ~= nil then
    local seen = {}
    local entries = {}
    for k, v in pairs(resp.headers) do
      local low = k:lower()
      -- Prefer original-cased header names over duplicate lowercase keys
      if not seen[low] or k ~= low then
        seen[low] = { key = k, val = tostring(v) }
      end
    end
    for _, item in pairs(seen) do
      table.insert(entries, item)
    end
    table.sort(entries, function(a, b) return a.key:lower() < b.key:lower() end)
    for _, item in ipairs(entries) do
      table.insert(header_lines, string.format("%s: %s", item.key, item.val))
    end
  end

  return header_lines
end

---@class NuntioPreparedBody
---@field lines string[]
---@field filetype string
---@field notice string|nil
---@field is_binary boolean
---@field is_empty boolean
---@field is_filtered boolean
---@field label string

--- Unified body renderer shared by both `Body` and `All` views.
--- Handles binary detection, empty/HEAD/204 responses, active JQ/JSONPath filters,
--- max_size truncation, content-type detection, and lossless JSON formatting consistently.
---@param resp NuntioStoredResponse
---@param active_filter string
---@param max_size integer
---@return NuntioPreparedBody
local function prepare_body(resp, active_filter, max_size)
  local raw_body = resp.body or ""
  if resp.stream and active_filter == "" then
    if resp.stream.kind == "grpc" then
      local trimmed = raw_body:gsub("\r?\n$", "")
      local lines = trimmed ~= "" and Utils.split_lines(trimmed) or {}
      if #lines == 0 then
        if resp.stream.state == "open" then
          lines = { "Waiting for gRPC stream messages…" }
        else
          lines = {
            string.format("No gRPC stream messages received (%s)", Format.format_status(resp, false)),
          }
          if resp.grpc_message and resp.grpc_message ~= "" then
            local safe_msg = Sensitive.sanitize_grpc_message(resp.grpc_message, resp.secret_values)
            if safe_msg ~= "" then
              table.insert(lines, "Message: " .. safe_msg)
            end
          end
        end
      end
      return {
        lines = lines,
        filetype = trimmed ~= "" and "json" or "text",
        is_binary = false,
        is_empty = trimmed == "",
        is_filtered = false,
        label = "gRPC STREAM",
      }
    end
    local lines = Utils.split_lines(raw_body)
    if raw_body == "" then
      lines = { resp.stream.state == "open" and "Waiting for events…" or "No events received." }
    end
    return {
      lines = lines,
      filetype = "text",
      is_binary = false,
      is_empty = raw_body == "",
      is_filtered = false,
      label = "EVENT STREAM",
    }
  end
  local is_bin, bin_ct = Format.is_binary(raw_body, resp.headers)

  if is_bin then
    return {
      lines = {
        string.format("Binary response (%s, %s)", bin_ct or "application/octet-stream", Format.format_bytes(Format.response_size(resp))),
        "",
        "Binary payloads are not rendered as text.",
        "Save to disk with `>>! ./output.bin` or press <Tab> to inspect headers.",
      },
      filetype = "text",
      notice = nil,
      is_binary = true,
      is_empty = false,
      is_filtered = false,
      label = "BINARY",
    }
  end

  if raw_body == "" then
    if Grpc.is_grpc(resp) then
      local empty_lines = {
        string.format("No response body (%s)", Format.format_status(resp, false)),
      }
      if resp.grpc_message and resp.grpc_message ~= "" then
        local safe_msg = Sensitive.sanitize_grpc_message(resp.grpc_message, resp.secret_values)
        if safe_msg ~= "" then
          table.insert(empty_lines, "Message: " .. safe_msg)
        end
      end
      table.insert(empty_lines, "Switch to Headers with <Tab> or :Nuntio view headers to inspect metadata and trailers.")
      return {
        lines = empty_lines,
        filetype = "text",
        notice = nil,
        is_binary = false,
        is_empty = true,
        is_filtered = false,
        label = "EMPTY",
      }
    end
    local reason = resp.method == "HEAD"
      and string.format("No response body (HEAD %s)", Format.format_status(resp, false))
      or string.format("No response body (HTTP %s)", Format.format_status(resp, false))
    return {
      lines = {
        reason,
        "Switch to Headers with <Tab> or :Nuntio view headers.",
      },
      filetype = "text",
      notice = nil,
      is_binary = false,
      is_empty = true,
      is_filtered = false,
      label = "EMPTY",
    }
  end

  local notice = nil
  if active_filter ~= "" then
    local Filter = require("nuntio.ui.filter")
    local ok, res = Filter.eval(raw_body, active_filter)
    if ok then
      local f_ft = detect_filetype({}, res)
      local formatted = (f_ft == "json") and format_body(res) or res
      local f_lines = Utils.split_lines(formatted)
      if #f_lines == 0 then f_lines = { "" } end
      return {
        lines = f_lines,
        filetype = f_ft,
        notice = nil,
        is_binary = false,
        is_empty = false,
        is_filtered = true,
        label = f_ft:upper() .. " (FILTERED)",
      }
    else
      notice = "Filter matched nothing: " .. active_filter
    end
  end

  local body_ft = detect_filetype(resp.headers, raw_body)
  local display_body = raw_body
  if #display_body > max_size then
    notice = string.format("Truncated: showing %s of %s (raw body preserved for copy/filter)",
      Format.format_bytes(max_size), Format.format_bytes(#display_body))
    display_body = display_body:sub(1, max_size)
  elseif body_ft == "json" then
    display_body = format_body(display_body)
  end

  local lines = Utils.split_lines(display_body)
  if #lines == 0 then lines = { "" } end

  return {
    lines = lines,
    filetype = body_ft,
    notice = notice,
    is_binary = false,
    is_empty = false,
    is_filtered = false,
    label = body_ft:upper(),
  }
end

--- Tear down any embedded Tree-sitter highlighter/LanguageTree and buffer-local syntax rules on `buf`.
---@param buf integer
local function clear_embedded_highlighting(buf)
  local entry = embedded_ts[buf]
  if entry then
    pcall(function()
      if entry.hl and entry.hl.destroy then
        entry.hl:destroy()
      end
    end)
    pcall(function()
      if entry.tree and entry.tree.destroy then
        entry.tree:destroy()
      end
    end)
    embedded_ts[buf] = nil
  end
  if buf and vim.api.nvim_buf_is_valid(buf) then
    pcall(vim.treesitter.stop, buf)
    pcall(vim.api.nvim_buf_call, buf, function()
      vim.cmd("silent! syntax clear")
      vim.b.current_syntax = nil
    end)
  end
end

--- Apply semantic extmarks to HTTP status lines and `Key: Value` header lines.
---@param buf integer
---@param lines string[]
---@param start_row integer 0-based inclusive
---@param end_row integer 0-based inclusive
local function apply_http_header_extmarks(buf, lines, start_row, end_row)
  for row = start_row, end_row do
    local line = lines[row + 1]
    if line and line ~= "" then
      local proto_s, proto_e, proto_str, code_str = line:find("^(HTTP/[%d%.]+)%s+(%d+)")
      if proto_s and proto_str and code_str then
        pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, proto_s - 1, {
          end_col = proto_s - 1 + #proto_str,
          hl_group = "NuntioHelpSection",
          priority = 125,
        })
        pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, proto_e - #code_str, {
          end_col = #line,
          hl_group = Highlights.get_status_hl(tonumber(code_str)),
          priority = 125,
        })
      elseif line:match("^gRPC%s+[A-Z_]+%s+%(%d+%)$") then
        local g_code = tonumber(line:match("%((%d+)%)$"))
        pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, 0, {
          end_col = 4,
          hl_group = "NuntioMethodGrpc",
          priority = 125,
        })
        pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, 5, {
          end_col = #line,
          hl_group = (g_code == 0) and "NuntioStatus2xx" or "NuntioStatusError",
          priority = 125,
        })
      elseif line == "Initial Metadata:" or line == "Trailers:" then
        pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, 0, {
          end_col = #line,
          hl_group = "NuntioResponseSection",
          priority = 125,
        })
      else
        local key = line:match("^([A-Za-z0-9_%.%-]+)%s*:")
        local colon_idx = key and line:find(":", 1, true)
        if key and colon_idx then
          pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, 0, {
            end_col = #key,
            hl_group = "NuntioHeaderKey",
            priority = 125,
          })
          pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, colon_idx - 1, {
            end_col = colon_idx,
            hl_group = "NuntioHeaderDelim",
            priority = 125,
          })
          if #line > colon_idx then
            pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, colon_idx, {
              end_col = #line,
              hl_group = "NuntioHeaderVal",
              priority = 125,
            })
          end
        elseif line:match("^%(No response headers") then
          pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, 0, {
            end_col = #line,
            hl_group = "Comment",
            priority = 125,
          })
        end
      end
    end
  end
end

--- Apply semantic extmarks to section heading lines like `RESPONSE HEADERS · HTTP/2` or `RESPONSE BODY · JSON`.
---@param buf integer
---@param row integer 0-based line index
---@param line string
local function apply_section_heading_extmark(buf, row, line)
  local sep = Format.symbol("sep")
  local sep_s, sep_e = line:find(sep, 1, true)
  if sep_s then
    pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, 0, {
      end_col = sep_s - 1,
      hl_group = "NuntioResponseSection",
      priority = 130,
    })
    pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, sep_s - 1, {
      end_col = sep_e,
      hl_group = "NuntioWinbarSep",
      priority = 130,
    })
    if #line > sep_e then
      pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, sep_e, {
        end_col = #line,
        hl_group = "NuntioResponseEndpoint",
        priority = 130,
      })
    end
  else
    pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, 0, {
      end_col = #line,
      hl_group = "NuntioResponseSection",
      priority = 130,
    })
  end
end

--- Apply mixed-language syntax highlighting to the body region of the `All` view.
--- Primary: private Tree-sitter LanguageTree restricted via `set_included_regions` (never pollutes Body parser).
--- Fallback: Neovim runtime `:syntax include` restricted to the body line range (`syntax/<ft>.vim`).
---@param buf integer
---@param body_ft string
---@param body_start_row integer 0-based start row of body payload
---@param content_lines string[]
---@return "treesitter"|"syntax"|"none"
local function apply_embedded_body_highlighting(buf, body_ft, body_start_row, content_lines)
  if not EMBEDDED_BODY_LANGS[body_ft] or body_start_row >= #content_lines then
    return "none"
  end

  local end_row = #content_lines - 1
  local end_col = #(content_lines[#content_lines] or "")

  -- 1. Try Tree-sitter range highlighting with a private LanguageTree
  local ts_lang = (vim.treesitter.language and vim.treesitter.language.get_lang and vim.treesitter.language.get_lang(body_ft)) or body_ft
  local has_query = pcall(function()
    local q = vim.treesitter.query.get(ts_lang, "highlights")
    assert(q ~= nil)
  end)

  if has_query and vim.treesitter.languagetree and vim.treesitter.highlighter then
    local ok_ts, entry = pcall(function()
      local lt = vim.treesitter.languagetree.new(buf, ts_lang)
      lt:set_included_regions({ { { body_start_row, 0, end_row, end_col } } })
      lt:parse(true)
      local hl = vim.treesitter.highlighter.new(lt)
      return { tree = lt, hl = hl }
    end)
    if ok_ts and entry and entry.hl then
      embedded_ts[buf] = entry
      return "treesitter"
    end
  end

  -- 2. Fallback to Neovim's built-in Vim syntax include restricted to body lines
  local syn_files = vim.api.nvim_get_runtime_file("syntax/" .. body_ft .. ".vim", false)
  if #syn_files > 0 then
    local ok_syn = pcall(vim.api.nvim_buf_call, buf, function()
      vim.cmd("silent! syntax clear")
      vim.b.current_syntax = nil
      local cluster = "@NuntioBody_" .. body_ft
      vim.cmd("silent! syntax include " .. cluster .. " syntax/" .. body_ft .. ".vim")
      vim.b.current_syntax = "nuntio_response"
      vim.cmd(string.format("syntax region NuntioBodyRegion start=/\\%%%dl/ end=/\\%%$/ contains=%s", body_start_row + 1, cluster))
      vim.cmd("syntax sync fromstart")
    end)
    if ok_syn then
      return "syntax"
    end
  end

  return "none"
end

--- Compute clean split/float dimensions from config fractions or fixed cell counts.
---@param value number
---@param total integer
---@param min_val integer
---@param max_val integer
---@return integer
local function resolve_dimension(value, total, min_val, max_val)
  local dim
  if value <= 1 then
    dim = math.floor(total * value)
  else
    dim = math.floor(value)
  end
  return math.max(min_val, math.min(max_val, dim))
end

--- Format chain timeline view (restrained, width-safe, no rigid 80-col ASCII boxes)
---@param resp NuntioStoredResponse
---@return string[]
local function format_chain(resp)
  local lines = {}
  local chain = resp.chain
  local sep = Format.symbol("sep")

  if not chain or not chain.steps or #chain.steps == 0 then
    if resp.exported_vars and next(resp.exported_vars) ~= nil then
      table.insert(lines, "EXECUTION CHAIN — Upstream Variable Provider")
      table.insert(lines, "")
      table.insert(lines, "Exported session variables:")
      for var_name, info in pairs(resp.exported_vars) do
        local val = info.val or Store.get_global(var_name)
        local src = info.path and (" (from " .. tostring(info.path) .. ")") or ""
        table.insert(lines, string.format("  {{%s}} = %q%s", var_name, tostring(val), src))
      end
      table.insert(lines, "")
      local sample_var = next(resp.exported_vars) or "variable"
      table.insert(lines, string.format("Reference downstream via {{%s}}.", sample_var))
      return lines
    end

    table.insert(lines, "EXECUTION CHAIN")
    table.insert(lines, "")
    table.insert(lines, "This request executed directly without prerequisites or downstream chains.")
    table.insert(lines, "")
    table.insert(lines, "To chain requests in a document:")
    table.insert(lines, '  Explicit path:    {{login.response.body.$.access_token}}')
    table.insert(lines, '  Session export:   # @env-json-key token = $.access_token')
    return lines
  end

  local total_elapsed = 0
  local successful_steps = 0

  table.insert(lines, string.format("EXECUTION CHAIN TIMELINE (%s)", chain.id or "manual"))
  table.insert(lines, "")

  for i, step in ipairs(chain.steps) do
    total_elapsed = total_elapsed + (step.time or 0)
    local step_is_grpc = Grpc.is_grpc(step)
    local step_ok
    local status_sym
    if step_is_grpc then
      local gcode = step.grpc_status ~= nil and step.grpc_status or step.status
      step_ok = tonumber(gcode) == 0
      status_sym = step_ok and Format.symbol("ok") or Format.symbol("fail")
    else
      step_ok = step.status >= 200 and step.status < 400
      status_sym = (step.status >= 200 and step.status < 300) and Format.symbol("ok")
        or (step.status >= 300 and step.status < 400) and "->"
        or Format.symbol("fail")
    end
    if step_ok then
      successful_steps = successful_steps + 1
    end

    local size_str = ""
    if step.size and step.size > 0 then
      size_str = sep .. Format.format_bytes(step.size)
    end

    local is_current = (step.name == resp.name)
    local role = step.is_prereq and "(Upstream Prerequisite)" or "(Downstream Consumer)"
    if is_current then
      role = role .. " [Active View]"
    end

    local step_status_str = step_is_grpc and Format.format_status(step, false)
      or string.format("%d %s", step.status, step.status_text or "")

    table.insert(lines, string.format("[%d/%d] %s %s", i, #chain.steps, step.method, Format.sanitize_url(step.url)))
    table.insert(lines, string.format("      Target: %s %s", step.name, role))
    table.insert(lines, string.format("      Status: %s %s%s%s%s",
      status_sym, step_status_str, sep, Format.format_duration(step.time or 0), size_str))

    local has_exports = step.exported and next(step.exported) ~= nil
    local has_injected = step.injected and next(step.injected) ~= nil

    if has_exports then
      table.insert(lines, "      Exported:")
      for k, v in pairs(step.exported) do
        table.insert(lines, string.format("        %s -> %q", k, tostring(v)))
      end
    end

    if has_injected then
      table.insert(lines, "      Injected:")
      for k, v in pairs(step.injected) do
        table.insert(lines, string.format("        %s -> %q", k, tostring(v)))
      end
    end

    if i < #chain.steps then
      table.insert(lines, "      |")
      table.insert(lines, "      v (piped into dependent request)")
    end
    table.insert(lines, "")
  end

  table.insert(lines, string.format("Chain Summary: %d/%d succeeded%s%s total%s%s",
    successful_steps, #chain.steps, sep, Format.format_duration(total_elapsed), sep, chain.id or "manual"))

  return lines
end

--- Format stats panel using unified duration and byte formatting
---@param resp NuntioStoredResponse
---@return string[]
local function format_stats(resp)
  local lines = {}
  table.insert(lines, "Request & Timing Metrics")
  table.insert(lines, "")
  if Format.request_title(resp) ~= "" then
    table.insert(lines, string.format("  %-18s %s", "Request:", Format.request_title(resp)))
  end
  table.insert(lines, string.format("  %-18s %s", "Method:", resp.method or "GET"))
  table.insert(lines, string.format("  %-18s %s", Grpc.is_grpc(resp) and "Target:" or "URL:", Format.sanitize_url(resp.url)))
  table.insert(lines, string.format("  %-18s %s", "Status:", Format.format_status(resp, false)))
  if Grpc.is_grpc(resp) then
    if resp.grpc_message and resp.grpc_message ~= "" then
      local safe_msg = Sensitive.sanitize_grpc_message(resp.grpc_message, resp.secret_values)
      if safe_msg ~= "" then
        table.insert(lines, string.format("  %-18s %s", "Message:", safe_msg))
      end
    end
    local proto_label = "gRPC"
    if resp.http_version and resp.http_version ~= "" then
      proto_label = proto_label .. " (" .. resp.http_version .. ")"
    end
    table.insert(lines, string.format("  %-18s %s", "Protocol:", proto_label))
  else
    local proto = detect_http_version(resp)
    if proto then
      table.insert(lines, string.format("  %-18s %s", "Protocol:", proto))
    end
  end
  table.insert(lines, string.format("  %-18s %s", "Duration:", Format.format_duration(resp.time or 0)))
  table.insert(lines, string.format("  %-18s %s", "Payload Size:", Format.format_bytes(Format.response_size(resp))))
  if resp.env and resp.env ~= "" then
    table.insert(lines, string.format("  %-18s %s", "Environment:", resp.env))
  end
  if resp.timestamp then
    table.insert(lines, string.format("  %-18s %s", "Executed At:", os.date("%Y-%m-%d %H:%M:%S", resp.timestamp)))
  end

  local s = resp.stats or {}
  if s.time_total or s.time_namelookup then
    table.insert(lines, "")
    table.insert(lines, "Transfer Breakdown")
    table.insert(lines, "")
    if s.time_namelookup then
      table.insert(lines, string.format("  %-18s %s", "DNS Lookup:", Format.format_duration((tonumber(s.time_namelookup) or 0) * 1000)))
    end
    if s.time_connect then
      table.insert(lines, string.format("  %-18s %s", "TCP Connect:", Format.format_duration((tonumber(s.time_connect) or 0) * 1000)))
    end
    if s.time_appconnect then
      table.insert(lines, string.format("  %-18s %s", "TLS Handshake:", Format.format_duration((tonumber(s.time_appconnect) or 0) * 1000)))
    end
    if s.time_starttransfer then
      table.insert(lines, string.format("  %-18s %s", "TTFB (1st Byte):", Format.format_duration((tonumber(s.time_starttransfer) or 0) * 1000)))
    end
    if s.time_total then
      table.insert(lines, string.format("  %-18s %s", "Total Transfer:", Format.format_duration((tonumber(s.time_total) or 0) * 1000)))
    end
    if s.size_download then
      table.insert(lines, string.format("  %-18s %s", "Download Size:", Format.format_bytes(tonumber(s.size_download) or 0)))
    end
  end

  return lines
end

--- Apply semantic colorscheme-native highlights to the Stats view
---@param buf integer
---@param lines string[]
---@param resp NuntioStoredResponse
local function apply_stats_highlights(buf, lines, resp)
  for i, line in ipairs(lines) do
    local row = i - 1
    if line == "Request & Timing Metrics" or line == "Transfer Breakdown" then
      pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, 0, {
        end_col = #line,
        hl_group = "NuntioResponseTitle",
      })
    else
      local key_s, key_e, key_name = line:find("^%s+([^:]+:)")
      if key_s then
        -- Highlight key label
        local label_start = line:find("[^%s]") - 1
        pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, label_start, {
          end_col = key_e,
          hl_group = "NuntioHelpSection",
        })

        -- Locate value after key label
        local val_s = line:find("[^%s]", key_e + 1)
        if val_s then
          local val_hl = "Normal"
          if key_name == "Method:" then
            val_hl = Highlights.get_method_hl(resp.method)
          elseif key_name == "URL:" or key_name == "Target:" then
            val_hl = "NuntioUrl"
          elseif key_name == "Status:" then
            val_hl = Highlights.get_response_status_hl(resp)
          elseif key_name == "Protocol:" then
            val_hl = "NuntioBadgeBlue"
          elseif key_name == "Duration:" then
            val_hl = Highlights.get_latency_hl(resp.time)
          elseif key_name == "Payload Size:" or key_name == "Download Size:" then
            val_hl = "Number"
          elseif key_name == "Environment:" then
            val_hl = "NuntioVariable"
          elseif key_name == "Executed At:" then
            val_hl = "Comment"
          elseif key_name == "DNS Lookup:" or key_name == "TCP Connect:" or key_name == "TLS Handshake:"
            or key_name == "TTFB (1st Byte):" or key_name == "Total Transfer:"
          then
            val_hl = "Number"
          end

          pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, val_s - 1, {
            end_col = #line,
            hl_group = val_hl,
          })
        end
      end
    end
  end
end

--- Apply semantic highlights to the Chain timeline view
---@param buf integer
---@param lines string[]
local function apply_chain_highlights(buf, lines)
  for i, line in ipairs(lines) do
    local row = i - 1
    if line:match("^EXECUTION CHAIN") then
      pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, 0, {
        end_col = #line,
        hl_group = "NuntioResponseTitle",
      })
    elseif line:match("^Chain Summary:") then
      pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, 0, {
        end_col = #line,
        hl_group = "NuntioChainSummary",
      })
    elseif line:match("^%[%d+/%d+%]") then
      local b_s, b_e = line:find("^%[%d+/%d+%]")
      if b_s then
        pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, b_s - 1, {
          end_col = b_e,
          hl_group = "NuntioChainNode",
        })
      end
      local m_s, m_e, method = line:find("(%u+)%s+", (b_e or 0) + 1)
      if m_s and method then
        pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, m_s - 1, {
          end_col = m_s - 1 + #method,
          hl_group = Highlights.get_method_hl(method),
        })
      end
      local u_s, u_e = line:find("https?://%S+")
      if u_s then
        pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, u_s - 1, {
          end_col = u_e,
          hl_group = "NuntioUrl",
        })
      end
    elseif line:match("^%s+[|v]%s*") then
      pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, 0, {
        end_col = #line,
        hl_group = "NuntioChainEdge",
      })
    else
      local l_s, l_e, lbl = line:find("^%s+(%a+:)")
      if l_s then
        local first_non_ws = line:find("[^%s]") - 1
        pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, first_non_ws, {
          end_col = l_e,
          hl_group = "NuntioHelpSection",
        })
        if lbl == "Status:" then
          local code_str = line:match("(%d%d%d)", l_e + 1)
          local val_s = line:find("[^%s]", l_e + 1)
          if val_s and code_str then
            pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, val_s - 1, {
              end_col = #line,
              hl_group = Highlights.get_status_hl(tonumber(code_str)),
            })
          end
        end
      else
        local arrow_s, arrow_e = line:find("->", 1, true)
        if arrow_s then
          local first_non_ws = (line:find("[^%s]") or 1) - 1
          pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, first_non_ws, {
            end_col = arrow_s - 1,
            hl_group = "NuntioChainVar",
          })
          pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, arrow_s - 1, {
            end_col = arrow_e,
            hl_group = "NuntioChainArrow",
          })
          pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, arrow_e, {
            end_col = #line,
            hl_group = "NuntioChainVal",
          })
        end
      end
    end
  end
end

--- Apply semantic highlights to raw cURL verbose trace lines (*, >, <)
---@param buf integer
---@param lines string[]
local function apply_verbose_highlights(buf, lines)
  for i, line in ipairs(lines) do
    local row = i - 1
    local first = line:sub(1, 1)
    if first == "*" or first == "{" or first == "}" then
      pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, 0, {
        end_col = #line,
        hl_group = "Comment",
      })
    elseif first == ">" then
      pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, 0, {
        end_col = #line,
        hl_group = "DiagnosticInfo",
      })
    elseif first == "<" then
      pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, 0, {
        end_col = #line,
        hl_group = "DiagnosticOk",
      })
    end
  end
end

--- Format assertion results panel
---@param resp NuntioStoredResponse
---@return string[]
local function format_tests(resp)
  local lines = {}
  table.insert(lines, "Assertions")
  table.insert(lines, "")

  local summary = resp.assertions
  if not summary or summary.total == 0 then
    table.insert(lines, "  No assertions for this request.")
    table.insert(lines, "  Add one above the request line, e.g.  # @assert status == 200")
    return lines
  end

  local ok_sym = Format.symbol("ok")
  local fail_sym = Format.symbol("fail")

  if summary.failed == 0 then
    table.insert(lines, string.format("  Result:  %s %d/%d passed", ok_sym, summary.passed, summary.total))
  else
    table.insert(lines, string.format("  Result:  %s %d failed, %d/%d passed", fail_sym, summary.failed, summary.passed, summary.total))
  end
  table.insert(lines, "")

  for _, r in ipairs(summary.results) do
    table.insert(lines, string.format("  %s %s", r.ok and ok_sym or fail_sym, r.expr))
    if not r.ok then
      if r.expected then
        table.insert(lines, string.format("      expected: %s", r.expected))
      end
      if r.actual then
        table.insert(lines, string.format("      actual:   %s", r.actual))
      end
      if r.message then
        table.insert(lines, string.format("      reason:   %s", r.message))
      end
    end
  end

  return lines
end

--- Highlight heading, pass/fail markers, and expected/actual diffs in the Tests panel
---@param buf integer
---@param lines string[]
local function apply_tests_highlights(buf, lines)
  local ok_sym = Format.symbol("ok")
  local fail_sym = Format.symbol("fail")
  for i, line in ipairs(lines) do
    local row = i - 1
    if line == "Assertions" then
      pcall(vim.api.nvim_buf_set_extmark, buf, tests_ns, row, 0, {
        end_col = #line,
        hl_group = "NuntioResponseTitle",
      })
    else
      local r_s, r_e = line:find("Result:", 1, true)
      if r_s then
        pcall(vim.api.nvim_buf_set_extmark, buf, tests_ns, row, r_s - 1, {
          end_col = r_e,
          hl_group = "NuntioHelpSection",
        })
      end
      for _, detail_lbl in ipairs({ { "expected:", "NuntioAssertPass" }, { "actual:", "NuntioAssertFail" }, { "reason:", "DiagnosticWarn" } }) do
        local ds, de = line:find(detail_lbl[1], 1, true)
        if ds then
          pcall(vim.api.nvim_buf_set_extmark, buf, tests_ns, row, ds - 1, {
            end_col = de,
            hl_group = "Comment",
          })
          local vs = line:find("[^%s]", de + 1)
          if vs then
            pcall(vim.api.nvim_buf_set_extmark, buf, tests_ns, row, vs - 1, {
              end_col = #line,
              hl_group = detail_lbl[2],
            })
          end
        end
      end
      for _, mark in ipairs({ { ok_sym, "NuntioAssertPass" }, { fail_sym, "NuntioAssertFail" } }) do
        local s, e = line:find(mark[1], 1, true)
        if s then
          pcall(vim.api.nvim_buf_set_extmark, buf, tests_ns, row, s - 1, { end_col = e, hl_group = mark[2] })
        end
      end
    end
  end
end

--- Build the restrained virtual header displayed above line 1 (non-intrusive virt_lines_above).
--- Keeps line 1 of the buffer pure payload so native Vim motions, searches, folds, and yanks work cleanly.
---@param buf integer
---@param resp NuntioStoredResponse
---@param win_width integer
---@param notice? string
local function render_virtual_header(buf, resp, win_width, notice)
  vim.api.nvim_buf_clear_namespace(buf, header_ns, 0, -1)

  local cfg = Config.get()
  local resp_cfg = (cfg.ui and cfg.ui.response) or {}
  local wb_cfg = (cfg.ui and type(cfg.ui.winbar) == "table" and cfg.ui.winbar) or {}

  -- Always show critical notices (truncation, active filter) even when full header is disabled
  local show_header = resp_cfg.show_header ~= false
  local filter_expr = Session.get_filter(resp)

  if not show_header and not notice and not filter_expr then
    return
  end

  local avail_w = math.max(16, win_width - 2)
  local sep = Format.symbol("sep")
  local virt_lines = {}

  if show_header then
    local winbar_enabled = wb_cfg.enabled ~= false
    local title = Format.request_title(resp)
    local method = (resp.method or "GET"):upper()
    local endpoint = Format.format_endpoint(resp.url)
    if endpoint == "" then
      endpoint = Format.sanitize_url(resp.url)
    end

    -- Show history/env suffix in virtual header only when not already displayed in the winbar
    local title_suffix = ""
    if not winbar_enabled then
      if wb_cfg.show_history_position and #Store.history > 1 then
        local idx = Store.index_of(resp)
        if idx then
          title_suffix = string.format(" [%d/%d]", idx, #Store.history)
        end
      end
      if wb_cfg.show_env and resp.env and resp.env ~= "" then
        title_suffix = title_suffix .. sep .. resp.env
      end
    end

    local has_distinct_title = title ~= "" and title ~= (method .. " " .. endpoint)
    if has_distinct_title then
      local title_budget = math.max(8, avail_w - vim.fn.strdisplaywidth(title_suffix))
      local line1_chunks = {
        { " " .. Format.truncate_display(title, title_budget), "NuntioResponseTitle" },
      }
      if title_suffix ~= "" then
        table.insert(line1_chunks, { title_suffix, "NuntioResponseEndpoint" })
      end
      table.insert(virt_lines, line1_chunks)
    end

    -- Line 2: Method + sanitized shortened endpoint
    local ep_budget = math.max(8, avail_w - #method - 2 - (not has_distinct_title and vim.fn.strdisplaywidth(title_suffix) or 0))
    local line2_chunks = {
      { " " .. method, Highlights.get_method_hl(method) },
      { " " .. Format.truncate_display(endpoint, ep_budget, "middle"), "NuntioResponseEndpoint" },
    }
    if not has_distinct_title and title_suffix ~= "" then
      table.insert(line2_chunks, { title_suffix, "NuntioResponseEndpoint" })
    end
    table.insert(virt_lines, line2_chunks)

    if Grpc.is_grpc(resp) and resp.grpc_message and resp.grpc_message ~= "" then
      local safe_msg = Sensitive.sanitize_grpc_message(resp.grpc_message, resp.secret_values)
      if safe_msg ~= "" then
        local msg_budget = math.max(8, avail_w - 10)
        table.insert(virt_lines, {
          { " Message: ", "NuntioResponseEndpoint" },
          { Format.truncate_display(safe_msg, msg_budget), Highlights.get_response_status_hl(resp) },
        })
      end
    end

    -- Metrics row (Status · Duration · Size · Assertions): rendered here ONLY when the winbar is disabled,
    -- avoiding duplicate metrics when the winbar already displays them.
    if not winbar_enabled then
      local s_icon = Format.status_icon(resp)
      local meta_chunks = {
        { " " .. s_icon .. Format.format_status(resp, avail_w < 30), Highlights.get_response_status_hl(resp) },
      }
      if resp.time ~= nil then
        table.insert(meta_chunks, { sep, "NuntioWinbarSep" })
        table.insert(meta_chunks, { Format.metric_prefix("duration") .. Format.format_duration(resp.time), "NuntioResponseEndpoint" })
      end
      if avail_w >= 26 then
        table.insert(meta_chunks, { sep, "NuntioWinbarSep" })
        table.insert(meta_chunks, { Format.metric_prefix("size") .. Format.format_bytes(Format.response_size(resp)), "NuntioResponseEndpoint" })
      end
      if has_tests_data(resp) and avail_w >= 38 then
        local t = resp.assertions
        local ok = t.failed == 0
        local sym = ok and Format.symbol("ok") or Format.symbol("fail")
        local hl = ok and "NuntioAssertPass" or "NuntioAssertFail"
        table.insert(meta_chunks, { sep, "NuntioWinbarSep" })
        table.insert(meta_chunks, { string.format("%s %d/%d", sym, t.passed, t.total), hl })
      end
      table.insert(virt_lines, meta_chunks)
    end
  end

  if filter_expr and filter_expr ~= "" then
    local clear_key = Keymaps.get_key("filter_clear")
    local hint = clear_key and (" (" .. clear_key .. " clear)") or ""
    local fp = Format.metric_prefix("filter")
    local expr_budget = math.max(8, avail_w - 9 - vim.fn.strdisplaywidth(fp) - vim.fn.strdisplaywidth(hint))
    table.insert(virt_lines, {
      { " " .. fp .. "Filter: " .. Format.truncate_display(filter_expr, expr_budget), "NuntioWinbarFilter" },
      { hint, "NuntioResponseEndpoint" },
    })
  end

  if notice and notice ~= "" then
    table.insert(virt_lines, {
      { " " .. Format.truncate_display(notice, avail_w), "NuntioResponseNotice" },
    })
  end

  if #virt_lines > 0 then
    local rule_ch = Format.icons_enabled() and "─" or "-"
    local rule_w = math.max(8, avail_w)
    table.insert(virt_lines, { { " " .. string.rep(rule_ch, rule_w), "NuntioResponseRule" } })
    table.insert(virt_lines, { { "", "Normal" } })

    pcall(vim.api.nvim_buf_set_extmark, buf, header_ns, 0, 0, {
      virt_lines_above = true,
      virt_lines = virt_lines,
    })
  end

  return #virt_lines
end

--- Render a restrained, width-aware window-local statusline for split response windows.
--- Displays the live JSONPath breadcrumb on the left when cursor is inside a JSON payload.
---@param win_width integer
---@param breadcrumb? string
---@return string
local function render_statusline(win_width, breadcrumb)
  local sep = Format.symbol("sep")
  local close_k = Keymaps.get_key("close")
  local filter_k = Keymaps.get_key("filter")
  local explore_k = Keymaps.get_key("json_explore")
  local help_k = Keymaps.get_key("help")
  local next_k = Keymaps.get_key("next_view")

  if breadcrumb and breadcrumb ~= "" then
    local right_parts = {}
    if explore_k then table.insert(right_parts, explore_k .. " Explore") end
    if help_k and win_width >= 48 then table.insert(right_parts, help_k .. " Help") end
    local right_text = table.concat(right_parts, sep)
    local right_w = vim.fn.strdisplaywidth(right_text)
    local path_budget = math.max(8, win_width - (right_w > 0 and (right_w + 4) or 2))
    local short_path = Format.truncate_display(breadcrumb, path_budget, "middle")
    if right_w > 0 and vim.fn.strdisplaywidth(short_path) + right_w + 4 <= win_width then
      return " %#NuntioExplorerPath#" .. Format.escape_statusline(short_path) .. "%*%=%#NuntioStatuslineMuted#" .. Format.escape_statusline(right_text) .. "%* "
    end
    return " %#NuntioExplorerPath#" .. Format.escape_statusline(Format.truncate_display(breadcrumb, math.max(8, win_width - 2), "middle")) .. "%* "
  end

  local parts = {}
  if close_k then table.insert(parts, close_k .. " Close") end
  if filter_k and win_width >= 36 then table.insert(parts, filter_k .. " Filter") end
  if next_k and win_width >= 54 then
    local label = next_k == "<Tab>" and "Tab" or next_k
    table.insert(parts, label .. " Views")
  end
  if help_k then table.insert(parts, help_k .. " Help") end

  local text = table.concat(parts, sep)
  if vim.fn.strdisplaywidth(text) + 2 > win_width then
    local short_parts = {}
    if close_k then table.insert(short_parts, close_k .. " Close") end
    if help_k then table.insert(short_parts, help_k .. " Help") end
    text = table.concat(short_parts, sep)
  end

  return " %#NuntioStatuslineMuted#" .. Format.escape_statusline(text) .. "%*"
end

--- Update the response statusline JSONPath breadcrumb when cursor moves in a JSON view.
local function update_cursor_statusline()
  if not last_json_context then return end
  local win = Session.state.winid
  if not win or not vim.api.nvim_win_is_valid(win) or Session.state.panel_mode ~= "response" then
    return
  end
  if vim.api.nvim_win_get_config(win).relative ~= "" then
    return
  end
  local ok, explorer = pcall(require, "nuntio.ui.json_explorer")
  if not ok then return end
  local bc = explorer.get_cursor_breadcrumb()
  if bc == last_statusline_breadcrumb then
    return
  end
  last_statusline_breadcrumb = bc
  local win_w = vim.api.nvim_win_get_width(win)
  vim.api.nvim_set_option_value("statusline", render_statusline(win_w, bc), { scope = "local", win = win })
end

--- Return the active JSON body context (buffer, body_start_row, json_str, resp) for JSON Explorer,
--- or nil if the currently rendered response view does not contain JSON.
---@return { buf: integer, view_id: string, body_start_row: integer, json_str: string, cache_key: string, resp: NuntioStoredResponse }|nil
function M.get_json_body_context()
  if not last_json_context then return nil end
  local buf = last_json_context.buf
  if not buf or not vim.api.nvim_buf_is_valid(buf) or buf ~= Session.state.bufnr then
    return nil
  end
  if Session.state.displayed_id ~= last_json_context.resp.id then
    return nil
  end
  return last_json_context
end

--- Register resize autocmds once so winbar, virtual header, and float geometry adapt cleanly.
local function ensure_resize_autocmds()
  if resize_autocmd_registered then return end
  resize_autocmd_registered = true

  local group = vim.api.nvim_create_augroup("NuntioResponseResize", { clear = true })
  vim.api.nvim_create_autocmd({ "WinResized", "VimResized" }, {
    group = group,
    callback = function()
      if not Session.is_showing_response(false) then return end
      local win = Session.state.winid
      -- Clamp floating window if terminal shrank below float size
      local wcfg = vim.api.nvim_win_get_config(win)
      if wcfg.relative ~= "" then
        local resp_cfg = Config.get().ui.response
        local width = resolve_dimension(resp_cfg.width or 0.45, vim.o.columns, 24, math.max(24, vim.o.columns - 4))
        local height = resolve_dimension(resp_cfg.height or 0.45, vim.o.lines, 8, math.max(8, vim.o.lines - 4))
        pcall(vim.api.nvim_win_set_config, win, {
          relative = "editor",
          width = width,
          height = height,
          row = math.max(0, math.floor((vim.o.lines - height) / 2)),
          col = math.max(0, math.floor((vim.o.columns - width) / 2)),
        })
      end
      M.refresh_chrome()
    end,
  })
end

--- Get or create the response content buffer and attach lifecycle autocmds & keymaps.
---@return integer
local function ensure_buffer()
  Highlights.setup()
  ensure_resize_autocmds()

  local buf = Session.state.bufnr
  if not buf or not vim.api.nvim_buf_is_valid(buf) then
    buf = vim.api.nvim_create_buf(false, true)
    vim.b[buf].nuntio_response = true
    vim.b[buf].nuntio_buffer_kind = "response"
    vim.api.nvim_set_option_value("buftype", "nofile", { buf = buf })
    vim.api.nvim_set_option_value("bufhidden", "hide", { buf = buf })
    vim.api.nvim_set_option_value("swapfile", false, { buf = buf })
    pcall(vim.api.nvim_buf_set_name, buf, "nuntio://response")
    Session.state.bufnr = buf
    Session.state.last_render_sig = nil

    Keymaps.apply_response_keymaps(buf)

    local group = vim.api.nvim_create_augroup("NuntioResponseBuf_" .. buf, { clear = true })
    vim.api.nvim_create_autocmd("CursorMoved", {
      group = group,
      buffer = buf,
      callback = function()
        update_cursor_statusline()
      end,
    })
    vim.api.nvim_create_autocmd({ "BufWipeout", "BufDelete" }, {
      group = group,
      buffer = buf,
      once = true,
      callback = function()
        clear_embedded_highlighting(buf)
        last_json_context = nil
        last_statusline_breadcrumb = nil
        local ok_exp, exp = pcall(require, "nuntio.ui.json_explorer")
        if ok_exp and exp.clear_cache then exp.clear_cache() end
        if Session.state.bufnr == buf then
          Session.state.bufnr = nil
          Session.state.displayed_id = nil
          Session.state.last_render_sig = nil
        end
        Keymaps.on_buf_wipe(buf)
        notify_document_markers()
      end,
    })
  end
  return buf
end

--- Attach window-close tracking so native `:q` / `<C-w>c` never leaves stale window IDs.
---@param win integer
local function watch_window(win)
  local group = vim.api.nvim_create_augroup("NuntioResponseWin_" .. win, { clear = true })
  vim.api.nvim_create_autocmd("WinClosed", {
    group = group,
    pattern = tostring(win),
    once = true,
    callback = function()
      if Session.state.winid == win then
        Session.state.winid = nil
        Session.state.panel_mode = nil
        Session.on_user_closed()
        notify_document_markers()
      end
    end,
  })
end

--- Apply consistent local window options to the panel window
---@param win integer
local function configure_panel_window(win)
  vim.api.nvim_set_option_value("wrap", false, { scope = "local", win = win })
  vim.api.nvim_set_option_value("number", false, { scope = "local", win = win })
  vim.api.nvim_set_option_value("relativenumber", false, { scope = "local", win = win })
  vim.api.nvim_set_option_value("signcolumn", "no", { scope = "local", win = win })
  vim.api.nvim_set_option_value("foldmethod", "indent", { scope = "local", win = win })
  vim.api.nvim_set_option_value("foldlevel", 99, { scope = "local", win = win })
  vim.api.nvim_set_option_value("foldenable", true, { scope = "local", win = win })
end

--- Open or reuse the panel window in the current tabpage.
--- Preserves caller focus unless `opts.focus == true`.
---@param buf? integer Buffer to display (defaults to response buffer)
---@param opts? { focus?: boolean, mode?: "response"|"load", float_title?: string }
---@return integer winid
local function open_window(buf, opts)
  opts = opts or {}
  buf = buf or ensure_buffer()
  local mode = opts.mode or "response"
  local should_focus = opts.focus == true

  local caller_win = vim.api.nvim_get_current_win()
  local cur_tab = vim.api.nvim_get_current_tabpage()

  -- Record originating editor window if caller is not already the response panel
  if caller_win ~= Session.state.winid and vim.api.nvim_win_is_valid(caller_win) then
    Session.state.origin_winid = caller_win
  end

  -- Reuse existing panel window in the current tabpage if valid
  if Session.is_window_open(true) then
    local win = Session.state.winid
    if vim.api.nvim_win_get_buf(win) ~= buf then
      vim.api.nvim_win_set_buf(win, buf)
      configure_panel_window(win)
    end
    Session.state.panel_mode = mode
    if should_focus and vim.api.nvim_get_current_win() ~= win then
      vim.api.nvim_set_current_win(win)
    end
    return win
  end

  -- If panel window exists on another tabpage, open a new window in the current tabpage
  -- without pulling the user to another tab.
  local cfg = Config.get()
  local resp_cfg = (cfg.ui and cfg.ui.response) or {}
  local layout = resp_cfg.layout or "split"

  local win
  if layout == "float" then
    local width = resolve_dimension(resp_cfg.width or 0.45, vim.o.columns, 24, math.max(24, vim.o.columns - 4))
    local height = resolve_dimension(resp_cfg.height or 0.45, vim.o.lines, 8, math.max(8, vim.o.lines - 4))
    local row = math.max(0, math.floor((vim.o.lines - height) / 2))
    local col = math.max(0, math.floor((vim.o.columns - width) / 2))

    local sep = Format.symbol("sep")
    local close_k = Keymaps.get_key("close") or "q"
    local help_k = Keymaps.get_key("help") or "?"

    win = vim.api.nvim_open_win(buf, should_focus, {
      relative = "editor",
      width = width,
      height = height,
      row = row,
      col = col,
      style = "minimal",
      border = "rounded",
      title = " " .. (opts.float_title or "HTTP Response") .. " ",
      title_pos = "center",
      footer = " " .. close_k .. " Close" .. sep .. help_k .. " Help ",
      footer_pos = "right",
    })
  else
    local pos = resp_cfg.position or "right"
    if pos == "right" then
      local width = resolve_dimension(resp_cfg.width or 0.45, vim.o.columns, 20, math.max(20, vim.o.columns - 10))
      vim.cmd("botright vsplit")
      vim.cmd(string.format("vertical resize %d", width))
    elseif pos == "left" then
      local width = resolve_dimension(resp_cfg.width or 0.45, vim.o.columns, 20, math.max(20, vim.o.columns - 10))
      vim.cmd("topleft vsplit")
      vim.cmd(string.format("vertical resize %d", width))
    elseif pos == "above" then
      local height = resolve_dimension(resp_cfg.height or 0.45, vim.o.lines, 6, math.max(6, vim.o.lines - 6))
      vim.cmd("topleft split")
      vim.cmd(string.format("resize %d", height))
    else
      local height = resolve_dimension(resp_cfg.height or 0.45, vim.o.lines, 6, math.max(6, vim.o.lines - 6))
      vim.cmd("botright split")
      vim.cmd(string.format("resize %d", height))
    end
    win = vim.api.nvim_get_current_win()
    vim.api.nvim_win_set_buf(win, buf)

    -- Restore caller focus when focus is not requested
    if not should_focus and vim.api.nvim_win_is_valid(caller_win) and vim.api.nvim_win_get_tabpage(caller_win) == cur_tab then
      vim.api.nvim_set_current_win(caller_win)
    end
  end

  Session.state.winid = win
  Session.state.panel_mode = mode

  configure_panel_window(win)
  watch_window(win)
  return win
end

--- Compute the effective view to render for a given response.
--- Falls back to "body" if a conditional tab ("chain"/"tests") does not apply to `resp`.
---@param resp NuntioStoredResponse
---@param requested_view string
---@return string
local function resolve_effective_view(resp, requested_view)
  if requested_view == "chain" and not has_chain_data(resp) then
    return "body"
  end
  if requested_view == "tests" and not has_tests_data(resp) then
    return "body"
  end
  return requested_view
end

--- Update winbar, virtual header, statusline, and float title without rewriting buffer text.
---@param notice? string
function M.refresh_chrome(notice)
  local resp = Session.get_selected()
  if not resp then return end

  if resp.stream then
    local stream_status
    if resp.stream.kind == "grpc" then
      local count = tonumber(resp.stream.messages) or 0
      local suffix = string.format(" (%d %s)", count, count == 1 and "msg" or "msgs")
      stream_status = (({
        open = "gRPC stream active",
        closed = "gRPC stream ended",
        cancelled = "gRPC stream cancelled",
        error = "gRPC stream interrupted",
      })[resp.stream.state] or "gRPC stream") .. suffix
    else
      stream_status = ({
        open = "Streaming events",
        closed = "Event stream ended",
        cancelled = "Event stream cancelled",
        error = "Event stream interrupted",
      })[resp.stream.state]
    end
    if resp.stream.bytes > #(resp.raw_body or "") then
      stream_status = stream_status .. " · showing latest " .. Format.format_bytes(#(resp.raw_body or ""))
    end
    notice = notice and (stream_status .. " · " .. notice) or stream_status
  end

  local win = Session.state.winid
  local buf = Session.state.bufnr
  local cfg = Config.get()
  local wb_cfg = (cfg.ui and type(cfg.ui.winbar) == "table" and cfg.ui.winbar) or {}
  local win_w = (win and vim.api.nvim_win_is_valid(win)) and vim.api.nvim_win_get_width(win) or math.floor(vim.o.columns * 0.45)

  local view_id = resolve_effective_view(resp, Session.get_active_view())

  local header_lines = 0
  if buf and vim.api.nvim_buf_is_valid(buf) then
    header_lines = render_virtual_header(buf, resp, win_w, notice) or 0
  end

  if win and vim.api.nvim_win_is_valid(win) and Session.state.panel_mode == "response" then
    if wb_cfg.enabled ~= false then
      vim.api.nvim_set_option_value("winbar", Winbar.render(view_id, resp, win_w), { scope = "local", win = win })
    else
      vim.api.nvim_set_option_value("winbar", "", { scope = "local", win = win })
    end

    local wcfg = vim.api.nvim_win_get_config(win)
    if wcfg.relative ~= "" then
      local title_text = Format.truncate_display(Format.request_title(resp), math.max(12, win_w - 6))
      pcall(vim.api.nvim_win_set_config, win, {
        title = " " .. title_text .. " ",
      })
    else
      local bc = nil
      if last_json_context and last_json_context.buf == buf then
        local ok_exp, exp = pcall(require, "nuntio.ui.json_explorer")
        if ok_exp then
          bc = exp.get_cursor_breadcrumb()
        end
      end
      last_statusline_breadcrumb = bc
      vim.api.nvim_set_option_value("statusline", render_statusline(win_w, bc), { scope = "local", win = win })
    end

    -- Reveal virtual header lines above line 1 when viewport is anchored at the top
    if header_lines > 0 then
      pcall(vim.api.nvim_win_call, win, function()
        local wv = vim.fn.winsaveview()
        if wv.topline == 1 and wv.topfill < header_lines then
          wv.topfill = header_lines
          vim.fn.winrestview(wv)
        end
      end)
    end
  end
end

--- Render content for the selected response and active view into the response buffer.
---@param resp NuntioStoredResponse
---@param force? boolean Bypass render signature memoization
local function render_view(resp, force)
  local buf = ensure_buffer()
  local cfg = Config.get()
  local resp_cfg = (cfg.ui and cfg.ui.response) or {}
  local max_size = resp_cfg.max_size or 1048576

  local view_id = resolve_effective_view(resp, Session.get_active_view())
  local active_filter = Session.get_filter(resp) or ""
  local stream_sig = resp.stream
    and (resp.stream.state .. "|" .. resp.stream.bytes .. "|" .. tostring(resp.stream.messages or 0))
    or ""
  local render_sig = string.format("%s|%s|%s|%d|%s", tostring(resp.id), view_id, active_filter, #(resp.body or ""), stream_sig)

  if not force and Session.state.last_render_sig == render_sig and Session.state.displayed_id == resp.id then
    M.refresh_chrome()
    return
  end

  vim.api.nvim_set_option_value("modifiable", true, { buf = buf })
  clear_embedded_highlighting(buf)

  local content_lines = {}
  local ft = "text"
  local notice = nil
  local all_layout = nil

  if view_id == "body" then
    local prepared = prepare_body(resp, active_filter, max_size)
    ft = prepared.filetype
    content_lines = prepared.lines
    notice = prepared.notice
  elseif view_id == "headers" then
    ft = "nuntio_headers"
    if Grpc.is_grpc(resp) then
      content_lines = Utils.split_lines(Grpc.format_raw_headers(resp, true))
    else
      content_lines = Utils.split_lines(resp.raw_headers or "")
      if #content_lines == 0 then
        content_lines = extract_final_header_lines(resp)
      end
      if #content_lines == 0 then
        content_lines = { "(No response headers captured)" }
      end
    end
  elseif view_id == "headers_body" then
    ft = "nuntio_response"
    local sep = Format.symbol("sep")
    local headers_heading
    local header_lines
    if Grpc.is_grpc(resp) then
      local proto_suffix = (resp.http_version and resp.http_version ~= "") and (sep .. resp.http_version) or ""
      headers_heading = "GRPC METADATA" .. proto_suffix
      header_lines = Utils.split_lines(Grpc.format_raw_headers(resp, true))
    else
      local proto = detect_http_version(resp)
      headers_heading = proto and ("RESPONSE HEADERS" .. sep .. proto) or "RESPONSE HEADERS"
      header_lines = extract_final_header_lines(resp)
    end
    table.insert(content_lines, headers_heading)

    local headers_start_row = 1
    if #header_lines == 0 then
      table.insert(content_lines, "(No response headers captured)")
    else
      for _, l in ipairs(header_lines) do
        table.insert(content_lines, l)
      end
    end
    local headers_end_row = #content_lines - 1

    table.insert(content_lines, "")

    local prepared = prepare_body(resp, active_filter, max_size)
    notice = prepared.notice
    local body_heading_row = #content_lines
    local body_heading = "RESPONSE BODY" .. sep .. prepared.label
    table.insert(content_lines, body_heading)

    local body_start_row = #content_lines
    for _, l in ipairs(prepared.lines) do
      table.insert(content_lines, l)
    end

    all_layout = {
      headers_heading_row = 0,
      headers_start_row = headers_start_row,
      headers_end_row = headers_end_row,
      body_heading_row = body_heading_row,
      body_start_row = body_start_row,
      body_ft = prepared.filetype,
      body_is_placeholder = prepared.is_binary or prepared.is_empty,
    }
  elseif view_id == "chain" then
    ft = "text"
    content_lines = format_chain(resp)
  elseif view_id == "verbose" then
    ft = "text"
    local v = resp.verbose or ""
    if #v > max_size then
      notice = string.format("Truncated trace: showing %s of %s", Format.format_bytes(max_size), Format.format_bytes(#v))
      v = v:sub(1, max_size)
    end
    content_lines = Utils.split_lines(v)
    if #content_lines == 0 then
      content_lines = { "(No raw cURL trace available for this response)" }
    end
  elseif view_id == "tests" then
    ft = "text"
    content_lines = format_tests(resp)
  elseif view_id == "stats" then
    ft = "text"
    content_lines = format_stats(resp)
  end

  -- Guard against NUL bytes in any line before setting buffer content
  for i, l in ipairs(content_lines) do
    if l:find("\0", 1, true) then
      content_lines[i] = l:gsub("%z", "\\0")
    end
  end

  vim.api.nvim_buf_set_lines(buf, 0, -1, false, content_lines)
  vim.api.nvim_buf_clear_namespace(buf, tests_ns, 0, -1)
  vim.api.nvim_buf_clear_namespace(buf, content_ns, 0, -1)
  vim.api.nvim_set_option_value("filetype", ft, { buf = buf })

  if view_id == "body" then
    if EMBEDDED_BODY_LANGS[ft] and not (vim.treesitter.highlighter and vim.treesitter.highlighter.active[buf]) then
      local ts_lang = (vim.treesitter.language and vim.treesitter.language.get_lang and vim.treesitter.language.get_lang(ft)) or ft
      local has_query = pcall(function()
        local q = vim.treesitter.query.get(ts_lang, "highlights")
        assert(q ~= nil)
      end)
      if has_query then
        if pcall(vim.treesitter.start, buf, ts_lang) then
          local active_hl = vim.treesitter.highlighter and vim.treesitter.highlighter.active[buf]
          if active_hl and active_hl.tree then
            pcall(function() active_hl.tree:parse(true) end)
          end
        end
      end
    end
  elseif view_id == "headers" then
    apply_http_header_extmarks(buf, content_lines, 0, #content_lines - 1)
  elseif view_id == "headers_body" and all_layout then
    apply_section_heading_extmark(buf, all_layout.headers_heading_row, content_lines[all_layout.headers_heading_row + 1])
    apply_http_header_extmarks(buf, content_lines, all_layout.headers_start_row, all_layout.headers_end_row)
    apply_section_heading_extmark(buf, all_layout.body_heading_row, content_lines[all_layout.body_heading_row + 1])
    if all_layout.body_is_placeholder then
      for row = all_layout.body_start_row, #content_lines - 1 do
        local line = content_lines[row + 1]
        if line and line ~= "" then
          pcall(vim.api.nvim_buf_set_extmark, buf, content_ns, row, 0, {
            end_col = #line,
            hl_group = "Comment",
          })
        end
      end
    else
      apply_embedded_body_highlighting(buf, all_layout.body_ft, all_layout.body_start_row, content_lines)
    end
  elseif view_id == "tests" then
    apply_tests_highlights(buf, content_lines)
  elseif view_id == "stats" then
    apply_stats_highlights(buf, content_lines, resp)
  elseif view_id == "chain" then
    apply_chain_highlights(buf, content_lines)
  elseif view_id == "verbose" then
    apply_verbose_highlights(buf, content_lines)
  end

  vim.api.nvim_set_option_value("modifiable", false, { buf = buf })

  Session.state.displayed_id = resp.id
  Session.state.last_render_sig = render_sig

  -- Update JSON Explorer context for Body & All JSON views
  last_json_context = nil
  last_statusline_breadcrumb = nil
  if view_id == "body" and ft == "json" then
    last_json_context = {
      buf = buf,
      view_id = view_id,
      body_start_row = 0,
      json_str = table.concat(content_lines, "\n"),
      cache_key = render_sig,
      resp = resp,
    }
  elseif view_id == "headers_body" and all_layout and all_layout.body_ft == "json" and not all_layout.body_is_placeholder then
    local body_slice = {}
    for i = all_layout.body_start_row + 1, #content_lines do
      table.insert(body_slice, content_lines[i])
    end
    last_json_context = {
      buf = buf,
      view_id = view_id,
      body_start_row = all_layout.body_start_row,
      json_str = table.concat(body_slice, "\n"),
      cache_key = render_sig,
      resp = resp,
    }
  end

  M.refresh_chrome(notice)
  notify_document_markers()
end

--- Refresh the response buffer for the currently selected response.
---@param force? boolean
function M.refresh(force)
  local resp = Session.get_selected()
  if not resp then return end
  render_view(resp, force)
end

--- Reapply response keymaps (e.g. after Config.setup changes ui.keymaps)
function M.refresh_keymaps()
  local buf = Session.state.bufnr
  if buf and vim.api.nvim_buf_is_valid(buf) then
    Keymaps.apply_response_keymaps(buf)
  end
  M.refresh_chrome()
end

--- Select a response and optionally open/render it without executing HTTP.
--- Preserves the response's true history position and active view.
---@param response NuntioStoredResponse
---@param opts? { open?: boolean, focus?: boolean, force?: boolean }
function M.select_response(response, opts)
  if not response then return end
  opts = opts or {}

  local cfg = Config.get()
  local resp_cfg = (cfg.ui and cfg.ui.response) or {}
  if resp_cfg.remember_view == false then
    Session.set_active_view(resp_cfg.default_view or "body")
  else
    Session.get_active_view()
  end

  Session.select(response)

  local should_open = opts.open ~= false
  if should_open then
    Session.on_user_opened()
    local focus = opts.focus
    if focus == nil then
      focus = resp_cfg.focus_on_open == true
    end
    open_window(ensure_buffer(), {
      focus = focus,
      mode = "response",
      float_title = Format.request_title(response),
    })
  end

  render_view(response, opts.force)
end

--- Called by Runner when an asynchronous HTTP request completes.
--- Respects `ui.response.auto_open`, `ui.response.focus_on_run`, and user dismissal while in flight.
---@param response NuntioStoredResponse
function M.on_response_received(response)
  if not response then return end

  local cfg = Config.get()
  local resp_cfg = (cfg.ui and cfg.ui.response) or {}
  if resp_cfg.remember_view == false then
    Session.set_active_view(resp_cfg.default_view or "body")
  else
    Session.get_active_view()
  end

  Session.select(response)

  local auto_open = resp_cfg.auto_open ~= false
  local already_open = Session.is_showing_response(true)

  -- If the user closed the panel while this request was running, respect their choice.
  if Session.state.dismissed_while_running then
    notify_document_markers()
    return
  end

  if auto_open or already_open then
    open_window(ensure_buffer(), {
      focus = resp_cfg.focus_on_run == true,
      mode = "response",
      float_title = Format.request_title(response),
    })
    render_view(response, true)
  else
    -- Keep buffer updated silently if it already exists, without opening a window
    if Session.state.bufnr and vim.api.nvim_buf_is_valid(Session.state.bufnr) then
      render_view(response, true)
    else
      notify_document_markers()
    end
  end
end

--- Refresh a live response only while it remains selected and visible.
---@param response NuntioStoredResponse
function M.on_stream_updated(response)
  if Session.state.selected_id ~= response.id then return end
  Session.select(response)
  if not Session.is_showing_response() then return end

  local win = Session.state.winid
  local view = resolve_effective_view(response, Session.get_active_view())
  local previous
  if view == "body" or view == "headers_body" then
    previous = vim.api.nvim_win_call(win, function()
      return { scroll = vim.fn.winsaveview(), at_end = vim.fn.line("w$") >= vim.fn.line("$") }
    end)
  end

  render_view(response, true)
  if previous and previous.at_end then
    vim.api.nvim_win_set_cursor(win, { vim.api.nvim_buf_line_count(Session.state.bufnr), 0 })
  elseif previous then
    vim.api.nvim_win_call(win, function() vim.fn.winrestview(previous.scroll) end)
  end
end

--- Display a specific response in the response window.
--- Unlike the legacy implementation, this preserves the response's true selection/history index.
---@param response NuntioStoredResponse
---@param opts? { focus?: boolean }
function M.display(response, opts)
  if not response then return end
  M.select_response(response, {
    open = true,
    focus = opts and opts.focus,
    force = true,
  })
end

--- Open the response window displaying the currently selected response (no HTTP execution).
---@param opts? { focus?: boolean }
---@return boolean opened
function M.open(opts)
  local resp = Session.get_selected()
  if not resp then
    vim.notify("Nuntio: no responses available.", vim.log.levels.INFO)
    return false
  end

  Session.on_user_opened()
  local cfg = Config.get()
  local resp_cfg = (cfg.ui and cfg.ui.response) or {}
  local focus = opts and opts.focus
  if focus == nil then
    focus = resp_cfg.focus_on_open == true
  end

  open_window(ensure_buffer(), {
    focus = focus,
    mode = "response",
    float_title = Format.request_title(resp),
  })
  render_view(resp, false)
  return true
end

--- Close the response panel window while preserving selected response, active tab, and filters.
function M.close()
  Session.on_user_closed()
  local win = Session.state.winid
  if not win or not vim.api.nvim_win_is_valid(win) then
    Session.state.winid = nil
    Session.state.panel_mode = nil
    notify_document_markers()
    return
  end

  local was_focused = (vim.api.nvim_get_current_win() == win)
  local origin = Session.state.origin_winid
  local tab = vim.api.nvim_win_get_tabpage(win)

  -- Handle case where the response window is the only window in the tabpage
  local tab_wins = vim.api.nvim_tabpage_list_wins(tab)
  local non_float = 0
  for _, w in ipairs(tab_wins) do
    if vim.api.nvim_win_get_config(w).relative == "" then
      non_float = non_float + 1
    end
  end
  local is_float = vim.api.nvim_win_get_config(win).relative ~= ""

  if not is_float and non_float <= 1 then
    vim.notify("Nuntio: cannot close the only window in this tab.", vim.log.levels.INFO)
    return
  end

  Session.state.winid = nil
  Session.state.panel_mode = nil
  pcall(vim.api.nvim_win_close, win, false)

  if was_focused and origin and vim.api.nvim_win_is_valid(origin) and vim.api.nvim_win_get_tabpage(origin) == tab then
    pcall(vim.api.nvim_set_current_win, origin)
  end

  notify_document_markers()
end

--- Toggle response panel window visibility without losing selected response or active view.
function M.toggle()
  if Session.is_window_open(true) then
    M.close()
  else
    M.open()
  end
end

--- Focus the response window, opening it first if necessary (never triggers HTTP execution).
---@return boolean focused
function M.focus()
  if Session.is_showing_response(true) then
    vim.api.nvim_set_current_win(Session.state.winid)
    return true
  end
  return M.open({ focus = true })
end

--- Show the latest executed response (never triggers HTTP execution).
---@param opts? { focus?: boolean }
---@return boolean shown
function M.show_last(opts)
  local latest = Store.get_last_response()
  if not latest then
    vim.notify("Nuntio: no responses available.", vim.log.levels.INFO)
    return false
  end
  M.select_response(latest, {
    open = true,
    focus = opts and opts.focus,
  })
  return true
end

--- Show the latest stored response associated with the request under cursor (never triggers HTTP execution).
---@param bufnr? integer
---@param lnum? integer 1-based cursor line
---@return boolean shown
function M.show_request_response(bufnr, lnum)
  bufnr = bufnr or vim.api.nvim_get_current_buf()
  if not Utils.is_http_document(bufnr) then
    vim.notify("Nuntio: move cursor to an HTTP request to inspect its response.", vim.log.levels.WARN)
    return false
  end

  if #Store.history == 0 then
    vim.notify("Nuntio: no responses available.", vim.log.levels.INFO)
    return false
  end

  lnum = lnum or vim.api.nvim_win_get_cursor(0)[1]
  local lines = vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
  local blocks = Document.parse_document(lines)
  local runnable = {}
  for _, b in ipairs(blocks) do
    if not b.is_shared then
      table.insert(runnable, b)
    end
  end

  local target = Document.get_block_at_line(runnable, lnum)
  if not target then
    vim.notify("Nuntio: no request found at cursor.", vim.log.levels.WARN)
    return false
  end

  local req_ref = RequestId.from_block(target, bufnr, runnable)
  local resp, meta = Store.find_response_for_request(req_ref, runnable)

  if resp then
    M.select_response(resp, { open = true })
    return true
  end

  if meta and meta.status == "ambiguous" then
    vim.notify(
      string.format("Nuntio: ambiguous match (%s); choose a response from history.", meta.reason or "multiple matches"),
      vim.log.levels.WARN
    )
    History.open({
      candidates = meta.candidates,
      prompt = "Nuntio — Select matching response:",
    })
    return false
  end

  vim.notify("Nuntio: this request has not been executed.", vim.log.levels.INFO)
  return false
end

--- Show another Nuntio buffer (e.g. the load report) in the shared panel window
--- without disturbing the selected HTTP response or active view tab.
---@param buf integer
---@param winbar? string
---@return integer winid
function M.show_buffer(buf, winbar)
  local cfg = Config.get()
  local wb_cfg = (cfg.ui and type(cfg.ui.winbar) == "table" and cfg.ui.winbar) or {}
  local winid = open_window(buf, {
    focus = false,
    mode = "load",
    float_title = "Load Test",
  })
  if winbar and wb_cfg.enabled ~= false then
    vim.api.nvim_set_option_value("winbar", winbar, { scope = "local", win = winid })
  end
  notify_document_markers()
  return winid
end

--- Get available view IDs for a response
---@param resp? NuntioStoredResponse
---@return string[]
function M.get_available_views(resp)
  local views = { "body", "headers", "headers_body" }
  if has_chain_data(resp) then
    table.insert(views, "chain")
  end
  if has_tests_data(resp) then
    table.insert(views, "tests")
  end
  table.insert(views, "stats")
  table.insert(views, "verbose")
  return views
end

--- Get user-facing view command names applicable to the currently selected response (for completion).
---@param resp? NuntioStoredResponse
---@return string[]
function M.get_view_completion_names(resp)
  resp = resp or Session.get_selected()
  local names = { "body", "headers", "all", "stats", "raw" }
  if has_chain_data(resp) then
    table.insert(names, "chain")
  end
  if has_tests_data(resp) then
    table.insert(names, "tests")
  end
  return names
end

--- Switch active response view (internal ID or user alias like "all"/"raw").
---@param view_id string
function M.switch_view(view_id)
  local norm = Config.normalize_view(view_id) or view_id
  Session.set_active_view(norm)
  local resp = Session.get_selected()
  if resp then
    render_view(resp, false)
  end
end

--- Public `:Nuntio view [name]` command handler with validation and helpful feedback.
---@param name? string
function M.set_view(name)
  if not name or name == "" then
    M.select_view_interactive()
    return
  end

  local norm = Config.normalize_view(name)
  if not norm then
    vim.notify(
      string.format("Nuntio: unknown view '%s' (available: body, headers, all, stats, raw, chain, tests).", tostring(name)),
      vim.log.levels.ERROR
    )
    return
  end

  local resp = Session.get_selected()
  if not resp then
    vim.notify("Nuntio: no responses available.", vim.log.levels.INFO)
    return
  end

  if norm == "chain" and not has_chain_data(resp) then
    vim.notify("Nuntio: chain view is not available for this response (no chained requests or exports).", vim.log.levels.INFO)
    return
  end
  if norm == "tests" and not has_tests_data(resp) then
    vim.notify("Nuntio: tests view is not available for this response (no # @assert directives).", vim.log.levels.INFO)
    return
  end

  Session.set_active_view(norm)
  if not Session.is_showing_response(true) then
    M.open()
  else
    render_view(resp, false)
  end
end

--- Interactive selector for available response views (keyboard-first `gV` / `:Nuntio view`).
function M.select_view_interactive()
  local resp = Session.get_selected()
  if not resp then
    vim.notify("Nuntio: no responses available.", vim.log.levels.INFO)
    return
  end

  local avail = {}
  for _, v in ipairs(M.get_available_views(resp)) do
    avail[v] = true
  end

  local current = resolve_effective_view(resp, Session.get_active_view())
  local items = {}
  for _, meta in ipairs(VIEW_META) do
    if avail[meta.id] then
      local marker = meta.id == current and (Format.icons_enabled() and "● " or "* ") or "  "
      table.insert(items, {
        id = meta.id,
        label = string.format("%s%-10s %s", marker, meta.label, meta.desc),
      })
    end
  end

  vim.ui.select(items, {
    prompt = "Select Response View:",
    format_item = function(item) return item.label end,
  }, function(choice)
    if choice then
      M.set_view(choice.id)
    end
  end)
end

--- Cycle to next available response view tab
function M.next_view()
  local resp = Session.get_selected()
  local views = M.get_available_views(resp)
  local current = Session.get_active_view()
  local curr_idx = 1
  for i, v in ipairs(views) do
    if v == current then
      curr_idx = i
      break
    end
  end
  local next_idx = (curr_idx % #views) + 1
  M.switch_view(views[next_idx])
end

--- Cycle to previous available response view tab
function M.prev_view()
  local resp = Session.get_selected()
  local views = M.get_available_views(resp)
  local current = Session.get_active_view()
  local curr_idx = 1
  for i, v in ipairs(views) do
    if v == current then
      curr_idx = i
      break
    end
  end
  local prev_idx = ((curr_idx - 2 + #views) % #views) + 1
  M.switch_view(views[prev_idx])
end

--- Open interactive history picker
---@param scope? string
function M.open_history_picker(scope)
  History.open(scope)
end

--- Diff selected response against previous
function M.diff_previous()
  History.diff_previous()
end

--- Navigate response history relative to the currently selected response
---@param delta integer
function M.nav_history(delta)
  local count = #Store.history
  if count == 0 then
    vim.notify("Nuntio: response history is empty.", vim.log.levels.INFO)
    return
  end

  local current_idx = Session.get_selected_index()
  if current_idx == 0 then current_idx = count end
  local target_idx = math.max(1, math.min(count, current_idx + delta))

  if target_idx == current_idx and Session.state.displayed_id == Store.history[target_idx].id then
    local edge = delta < 0 and "oldest" or "newest"
    vim.notify("Nuntio: already at the " .. edge .. " response in history.", vim.log.levels.INFO)
    return
  end

  local resp = Session.select_index(target_idx)
  if resp then
    render_view(resp, false)
  end
end

--- Copy the selected response body to clipboard (filtered if a filter is active)
function M.copy_body()
  local resp = Session.get_selected()
  if not resp then
    vim.notify("Nuntio: no responses available.", vim.log.levels.INFO)
    return
  end

  local text = resp.body or ""
  local active_filter = Session.get_filter(resp)
  if active_filter and active_filter ~= "" then
    local ok, filtered = require("nuntio.ui.filter").eval(text, active_filter)
    if ok then
      text = filtered
    end
  end

  vim.fn.setreg("+", text)
  vim.fn.setreg('"', text)
  vim.notify("Nuntio: response body copied to clipboard.", vim.log.levels.INFO)
end

--- Copy the selected response raw headers to clipboard
function M.copy_headers()
  local resp = Session.get_selected()
  if not resp or not resp.raw_headers then
    vim.notify("Nuntio: no response headers available.", vim.log.levels.INFO)
    return
  end
  vim.fn.setreg("+", resp.raw_headers)
  vim.fn.setreg('"', resp.raw_headers)
  vim.notify("Nuntio: response headers copied to clipboard.", vim.log.levels.INFO)
end

--- Copy the selected response's originating request as an executable cURL command.
--- Uses the stored request snapshot (never response headers/body).
function M.copy_as_curl()
  local resp = Session.get_selected()
  if not resp then
    vim.notify("Nuntio: no responses available.", vim.log.levels.INFO)
    return
  end

  if Grpc.is_grpc(resp) then
    vim.notify("Copy as curl is not available for gRPC requests.", vim.log.levels.WARN)
    return
  end

  local req = resp.request_snapshot or {
    method = resp.method or "GET",
    url = resp.url or "",
    headers = {},
    body = "",
  }
  local curl_cmd = CurlImport.to_curl_string(req)
  vim.fn.setreg("+", curl_cmd)
  vim.fn.setreg('"', curl_cmd)
  vim.notify("Nuntio: request copied as cURL command.", vim.log.levels.INFO)
end

--- Deprecated legacy toggle_view compatibility wrapper.
--- Preserves old semantics (opens latest if closed; swaps body/headers if open)
--- while guiding users to `:Nuntio toggle` and `:Nuntio view`.
function M.toggle_view()
  if not deprecated_toggle_warned then
    deprecated_toggle_warned = true
    vim.notify("Nuntio: `:Nuntio toggle_view` is deprecated; use `:Nuntio toggle` for visibility and `:Nuntio view` to switch tabs.", vim.log.levels.WARN)
  end

  if not Session.is_showing_response(true) then
    M.show_last()
    return
  end

  if Session.get_active_view() == "body" then
    M.switch_view("headers")
  else
    M.switch_view("body")
  end
end

--- Setup response buffer keymaps (delegates to Keymaps registry)
---@param buf integer
function M.setup_keymaps(buf)
  Keymaps.apply_response_keymaps(buf)
end

-- Bridge legacy field accesses (`View.bufnr`, `View.winid`, `View.active_view`, `View.history_idx`)
-- directly onto `Session` so Session remains the single source of truth.
return setmetatable(M, {
  __index = function(_, key)
    if key == "bufnr" then
      return Session.state.bufnr
    elseif key == "winid" then
      return Session.state.winid
    elseif key == "active_view" then
      return Session.get_active_view()
    elseif key == "history_idx" then
      return Session.get_selected_index()
    end
    return nil
  end,
  __newindex = function(tbl, key, val)
    if key == "bufnr" then
      Session.state.bufnr = val
    elseif key == "winid" then
      Session.state.winid = val
    elseif key == "active_view" then
      if val == nil then
        Session.state.active_view = nil
      else
        Session.set_active_view(val)
      end
    elseif key == "history_idx" then
      if type(val) == "number" and val >= 1 and Store.history[val] then
        Session.select_index(val)
      elseif val == 0 or val == nil then
        Session.select(nil)
      end
    else
      rawset(tbl, key, val)
    end
  end,
})
