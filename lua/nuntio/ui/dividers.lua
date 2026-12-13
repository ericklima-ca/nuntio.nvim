local Config = require("nuntio.config")
local Document = require("nuntio.parser.document")
local Format = require("nuntio.ui.format")
local Highlights = require("nuntio.ui.highlights")
local Inlay = require("nuntio.ui.inlay")
local RequestId = require("nuntio.request_id")
local Session = require("nuntio.ui.session")
local Utils = require("nuntio.utils")

local M = {}

local ns_id = vim.api.nvim_create_namespace("nuntio_dividers")
local header_ns_id = vim.api.nvim_create_namespace("nuntio_shared_headers")
local section_ns_id = vim.api.nvim_create_namespace("nuntio_sections")
local active_ns_id = vim.api.nvim_create_namespace("nuntio_active_request")
local displayed_ns_id = vim.api.nvim_create_namespace("nuntio_displayed_request")

--- Per-buffer cache of last cursor-active block start line to prevent redundant redraws
---@type table<integer, integer|nil>
local last_active_line_by_buf = {}

--- Render syntax-fix extmarks (shared block headers, multipart bodies, file includes, variables).
--- Always runs on .http buffers regardless of visual separator preferences.
---@param bufnr integer
---@param lines string[]
local function render_syntax_extmarks(bufnr, lines)
  vim.api.nvim_buf_clear_namespace(bufnr, header_ns_id, 0, -1)

  -- 1. Fix Tree-sitter URL misclassification for headers in ### Shared blocks
  for lnum = 0, #lines - 1 do
    local text = lines[lnum + 1]
    if text:match("^%s*###%s*[Ss]hared") then
      local cur = lnum + 1
      while cur < #lines do
        local cur_line = lines[cur + 1]
        if cur_line:match("^%s*###") then
          break
        end
        if not cur_line:match("^%s*[@#%/]") then
          local h_key = cur_line:match("^([A-Za-z0-9_%.%-]+)%s*:")
          if h_key and not cur_line:match("^[^:]+://") then
            pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, cur, 0, {
              end_col = #h_key,
              hl_group = "NuntioHeaderKey",
              priority = 130,
            })
            local colon_pos = cur_line:find(":", #h_key + 1, true)
            if colon_pos then
              pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, cur, colon_pos - 1, {
                end_col = colon_pos,
                hl_group = "NuntioHeaderDelim",
                priority = 130,
              })
              if #cur_line > colon_pos then
                pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, cur, colon_pos, {
                  end_col = #cur_line,
                  hl_group = "NuntioHeaderVal",
                  priority = 130,
                })
              end
            end
            for v_start, v_end in cur_line:gmatch("(){{%s*[^%s{}][^{}]*}}()") do
              pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, cur, v_start - 1, {
                end_col = v_end - 1,
                hl_group = "NuntioVariable",
                priority = 135,
              })
            end
          end
        end
        cur = cur + 1
      end
    end
  end

  -- 1b. Fix Tree-sitter URL misclassification for GRPC request lines and gRPC metadata
  local block_state = "preamble" -- "preamble" | "shared" | "grpc_headers" | "other"
  for lnum = 0, #lines - 1 do
    local line = lines[lnum + 1]
    if line:match("^%s*###") then
      if line:match("^%s*###%s*[Ss]hared") then
        block_state = "shared"
      else
        block_state = "preamble"
      end
    elseif block_state == "preamble" then
      if not line:match("^%s*$")
        and not line:match("^%s*#")
        and not line:match("^%s*//")
        and not line:match("^%s*@")
      then
        local lead, verb, ws, rest = line:match("^(%s*)([Gg][Rr][Pp][Cc])(%s+)(.*)$")
        if not verb then
          lead, verb, ws = line:match("^(%s*)([Gg][Rr][Pp][Cc])(%s*)$")
          rest = ""
        end
        if verb then
          local verb_start = #lead
          local verb_end = verb_start + #verb
          if verb_start > 0 then
            pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, 0, {
              end_col = verb_start,
              hl_group = "NuntioSyntaxReset",
              priority = 135,
            })
          end
          pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, verb_start, {
            end_col = verb_end,
            hl_group = "NuntioMethodGrpc",
            priority = 135,
          })
          if ws and #ws > 0 then
            pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, verb_end, {
              end_col = verb_end + #ws,
              hl_group = "NuntioSyntaxReset",
              priority = 135,
            })
          end
          if rest and rest ~= "" then
            local target_start = verb_end + #(ws or "")
            local trimmed_target, trailing_ws = rest:match("^(.-)(%s*)$")
            if trimmed_target and trimmed_target ~= "" then
              local target_end = target_start + #trimmed_target
              pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, target_start, {
                end_col = target_end,
                hl_group = "NuntioUrl",
                priority = 130,
              })
              for v_start, v_end in trimmed_target:gmatch("(){{%s*[^%s{}][^{}]*}}()") do
                pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, target_start + v_start - 1, {
                  end_col = target_start + v_end - 1,
                  hl_group = "NuntioVariable",
                  priority = 140,
                })
              end
              if trailing_ws and #trailing_ws > 0 then
                pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, target_end, {
                  end_col = target_end + #trailing_ws,
                  hl_group = "NuntioSyntaxReset",
                  priority = 135,
                })
              end
            end
          end
          block_state = "grpc_headers"
        else
          block_state = "other"
        end
      end
    elseif block_state == "grpc_headers" then
      if line:match("^%s*$")
        or line:match("^%s*[{[<]")
        or line:match("^%s*>>")
      then
        block_state = "other"
      elseif not line:match("^%s*#") and not line:match("^%s*//") then
        local lead, key = line:match("^(%s*)([A-Za-z0-9_%.%-]+)%s*:")
        if key and not line:match("^%s*[^:]+://") then
          local key_start = #lead
          local key_end = key_start + #key
          local colon_pos = line:find(":", key_end + 1, true)
          if colon_pos then
            pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, key_start, {
              end_col = key_end,
              hl_group = "NuntioHeaderKey",
              priority = 130,
            })
            pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, colon_pos - 1, {
              end_col = colon_pos,
              hl_group = "NuntioHeaderDelim",
              priority = 130,
            })
            if #line > colon_pos then
              pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, colon_pos, {
                end_col = #line,
                hl_group = "NuntioHeaderVal",
                priority = 130,
              })
              for v_start, v_end in line:gmatch("(){{%s*[^%s{}][^{}]*}}()") do
                if v_start > colon_pos then
                  pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, v_start - 1, {
                    end_col = v_end - 1,
                    hl_group = "NuntioVariable",
                    priority = 135,
                  })
                end
              end
            end
          end
        end
      end
    end
  end

  -- 2. Decorate body syntax (multipart forms, MIME boundaries, sub-headers, file includes, variables)
  local in_body = false
  for lnum = 0, #lines - 1 do
    local line = lines[lnum + 1]
    if line:match("^%s*###") then
      in_body = false
    elseif not in_body and line:match("^%s*$") then
      in_body = true
    elseif in_body then
      if line:match("^%s*%-%-%S+") then
        pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, 0, {
          end_col = #line,
          hl_group = "NuntioBannerDoubleDivider",
          priority = 130,
        })
      elseif line:match("^%s*[A-Za-z0-9_%-]+%s*:") and not line:match("^%s*[@#%/]") then
        local key = line:match("^%s*([A-Za-z0-9_%-]+)%s*:")
        local colon_idx = line:find(":")
        pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, 0, {
          end_col = #key,
          hl_group = "NuntioHeaderKey",
          priority = 130,
        })
        pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, colon_idx - 1, {
          end_col = colon_idx,
          hl_group = "NuntioHeaderDelim",
          priority = 130,
        })
        if #line > colon_idx then
          pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, colon_idx, {
            end_col = #line,
            hl_group = "NuntioHeaderVal",
            priority = 125,
          })
          for p_start, _, p_end in line:gmatch("()([A-Za-z0-9_%-]+)=()") do
            if p_start > colon_idx then
              pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, p_start - 1, {
                end_col = p_end - 1,
                hl_group = "NuntioDocVar",
                priority = 132,
              })
            end
          end
          for q_start, _, q_end in line:gmatch("()(\"[^\"]*\")()") do
            if q_start > colon_idx then
              pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, q_start - 1, {
                end_col = q_end - 1,
                hl_group = "NuntioHeaderVal",
                priority = 132,
              })
            end
          end
        end
      elseif line:match("^%s*([A-Za-z0-9_%-]+)%s*=(.*)$") and not line:match("^%s*@") then
        local key = line:match("^%s*([A-Za-z0-9_%-]+)%s*=")
        local eq_idx = line:find("=")
        pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, 0, {
          end_col = #key,
          hl_group = "NuntioDocVar",
          priority = 130,
        })
        pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, eq_idx - 1, {
          end_col = eq_idx,
          hl_group = "NuntioOperator",
          priority = 130,
        })
        local file_arrow = line:find("<", eq_idx)
        if file_arrow then
          pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, file_arrow - 1, {
            end_col = file_arrow,
            hl_group = "NuntioOperator",
            priority = 130,
          })
          local path_str = line:match("<%s*([^%s;]+)", eq_idx)
          if path_str then
            local path_start = line:find(path_str, file_arrow, true)
            pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, path_start - 1, {
              end_col = path_start - 1 + #path_str,
              hl_group = "NuntioUrl",
              priority = 130,
            })
          end
        end
        local type_start = line:find(";%s*type=")
        if type_start then
          pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, type_start - 1, {
            end_col = type_start,
            hl_group = "NuntioHeaderDelim",
            priority = 130,
          })
          local type_kw_start = line:find("type=", type_start)
          pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, type_kw_start - 1, {
            end_col = type_kw_start + 4,
            hl_group = "NuntioDocVar",
            priority = 130,
          })
          local mime = line:match("type=([^%s;]+)", type_start)
          if mime then
            local mime_start = line:find(mime, type_kw_start + 4, true)
            pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, mime_start - 1, {
              end_col = mime_start - 1 + #mime,
              hl_group = "NuntioHeaderVal",
              priority = 130,
            })
          end
        end
      elseif line:match("^%s*<[@%s]") then
        local path = line:match("^%s*<[@%s]%s*(%S+)")
        if path then
          local p_idx = line:find(path, 1, true)
          pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, 0, {
            end_col = p_idx - 1,
            hl_group = "NuntioOperator",
            priority = 130,
          })
          pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, p_idx - 1, {
            end_col = p_idx - 1 + #path,
            hl_group = "NuntioUrl",
            priority = 130,
          })
        end
      end

      for v_start, v_end in line:gmatch("(){{%s*[%w_%-$.]+%s*}}()") do
        pcall(vim.api.nvim_buf_set_extmark, bufnr, header_ns_id, lnum, v_start - 1, {
          end_col = v_end - 1,
          hl_group = "NuntioVariable",
          priority = 135,
        })
      end
    end
  end
end

--- Render optional separator rules on `###` boundaries.
--- Disabled by default (`ui.document.separators = false`) for a restrained document interface.
---@param bufnr integer
---@param lines string[]
local function render_separators(bufnr, lines)
  vim.api.nvim_buf_clear_namespace(bufnr, ns_id, 0, -1)

  local cfg = Config.get()
  local doc_cfg = (cfg.ui and cfg.ui.document) or {}
  local legacy = cfg.dividers or {}

  if not doc_cfg.separators then
    return
  end

  local is_legacy_explicit = legacy._explicit == true
  local style = legacy.style or "above"
  local rule_ch = Format.icons_enabled() and "─" or "-"

  -- Estimate window width for clean rule sizing
  local win_w = 72
  local winid = vim.fn.bufwinid(bufnr)
  if winid and winid ~= -1 and vim.api.nvim_win_is_valid(winid) then
    win_w = math.max(24, math.min(84, vim.api.nvim_win_get_width(winid) - 6))
  end

  for lnum = 0, #lines - 1 do
    local text = lines[lnum + 1]
    if text:match("^%s*###") then
      local is_shared = text:match("^%s*###%s*[Ss]hared") ~= nil
      local virt_lines = nil
      local virt_text = nil
      local virt_text_pos = "right_align"

      if is_legacy_explicit then
        -- Backward-compatible rendering when user explicitly configured legacy `dividers = { ... }`
        local icon = legacy.icon or ""
        local shared_icon = legacy.shared_icon or ""
        local show_hint = doc_cfg.run_hint == "all"

        if style == "above" or style == "both" then
          local line_chunks = {}
          if is_shared then
            table.insert(line_chunks, { "── ", "NuntioDivider" })
            local label = (shared_icon ~= "" and (shared_icon .. " ") or "") .. "SHARED DEFAULTS "
            table.insert(line_chunks, { label, "NuntioSharedKeyword" })
            table.insert(line_chunks, { string.rep(rule_ch, math.max(8, win_w - vim.fn.strdisplaywidth(label) - 3)), "NuntioDivider" })
          else
            table.insert(line_chunks, { "── ", "NuntioDivider" })
            if icon ~= "" and Format.icons_enabled() then
              table.insert(line_chunks, { icon .. " ", "NuntioDividerIcon" })
            end
            table.insert(line_chunks, { string.rep(rule_ch, math.max(8, win_w - 5)), "NuntioDivider" })
          end
          virt_lines = { line_chunks }
        end

        if is_shared then
          local badge = " [" .. (shared_icon ~= "" and (shared_icon .. " ") or "") .. "Auto-injected into all requests]"
          if style == "above" then
            virt_text = { { badge, "NuntioSharedBadge" } }
            virt_text_pos = "right_align"
          else
            local remaining = math.max(4, 45 - vim.fn.strdisplaywidth(text))
            virt_text = {
              { " " .. string.rep(rule_ch, remaining), "NuntioDivider" },
              { badge, "NuntioSharedBadge" },
            }
            virt_text_pos = "eol"
          end
        else
          if style == "above" then
            if show_hint then
              virt_text = {
                { " [", "NuntioRunHint" },
                { "▶", "NuntioStatus2xx" },
                { " <CR>]", "NuntioRunHint" },
              }
              virt_text_pos = "right_align"
            end
          elseif style == "eol" or style == "both" then
            local remaining = math.max(4, 70 - vim.fn.strdisplaywidth(text))
            virt_text = { { " " .. string.rep(rule_ch, remaining), "NuntioDivider" } }
            if show_hint then
              table.insert(virt_text, { " [", "NuntioRunHint" })
              table.insert(virt_text, { "▶", "NuntioStatus2xx" })
              table.insert(virt_text, { " <CR>]", "NuntioRunHint" })
            end
            virt_text_pos = "eol"
          end
        end
      else
        -- Restrained modern separator style (used in `detailed` preset or `ui.document.separators = true`)
        virt_lines = { { { string.rep(rule_ch, win_w), "NuntioDivider" } } }
        if is_shared then
          virt_text = { { " shared defaults", "NuntioSharedBadge" } }
          virt_text_pos = "right_align"
        end
      end

      local extmark_opts = { hl_mode = "combine" }
      if virt_lines then
        extmark_opts.virt_lines_above = true
        extmark_opts.virt_lines = virt_lines
      end
      if virt_text then
        extmark_opts.virt_text = virt_text
        extmark_opts.virt_text_pos = virt_text_pos
      end

      pcall(vim.api.nvim_buf_set_extmark, bufnr, ns_id, lnum, 0, extmark_opts)
    end
  end
end

--- Render subtle cursor-active request indicator (distinct from displayed-response indicator).
--- Only redraws when the cursor moves into a different request block.
---@param bufnr? integer
---@param force? boolean
function M.render_active(bufnr, force)
  bufnr = bufnr or vim.api.nvim_get_current_buf()
  if not Utils.is_http_document(bufnr) then
    return
  end

  local cfg = Config.get()
  local doc_cfg = (cfg.ui and cfg.ui.document) or {}
  local show_active_hl = doc_cfg.highlight_active_request ~= false
  local show_active_hint = doc_cfg.run_hint == "active"

  if not show_active_hl and not show_active_hint then
    vim.api.nvim_buf_clear_namespace(bufnr, active_ns_id, 0, -1)
    last_active_line_by_buf[bufnr] = nil
    return
  end

  -- Only highlight active request in the buffer currently focused in a window
  local cur_buf = vim.api.nvim_get_current_buf()
  if cur_buf ~= bufnr then
    vim.api.nvim_buf_clear_namespace(bufnr, active_ns_id, 0, -1)
    last_active_line_by_buf[bufnr] = nil
    return
  end

  local lines = vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
  local blocks = Document.parse_document(lines)
  local runnable = {}
  for _, b in ipairs(blocks) do
    if not b.is_shared then
      table.insert(runnable, b)
    end
  end

  local cursor_line = vim.api.nvim_win_get_cursor(0)[1]
  local active_block = nil
  for _, b in ipairs(runnable) do
    if cursor_line >= b.start_line and cursor_line <= b.end_line then
      active_block = b
      break
    end
  end

  local target_row = active_block and (active_block.start_line - 1) or nil
  if not force and last_active_line_by_buf[bufnr] == target_row then
    return
  end
  last_active_line_by_buf[bufnr] = target_row

  vim.api.nvim_buf_clear_namespace(bufnr, active_ns_id, 0, -1)
  if not target_row then
    return
  end

  local opts = { hl_mode = "combine", priority = 50 }
  if show_active_hl then
    opts.sign_text = Format.symbol("active")
    opts.sign_hl_group = "NuntioActiveRequest"
    local heading_line = lines[target_row + 1] or ""
    if heading_line:match("^%s*###") then
      opts.line_hl_group = "NuntioActiveSectionLine"
    end
  end

  -- Show subtle run hint only on the active request and only if no status badge is already there
  if show_active_hint and not Inlay.has_status_on_line(bufnr, target_row) then
    opts.virt_text = { { " :Nuntio run", "NuntioRunHint" } }
    opts.virt_text_pos = "right_align"
  end

  pcall(vim.api.nvim_buf_set_extmark, bufnr, active_ns_id, target_row, 0, opts)
end

--- Render subtle marker indicating which request produced the currently displayed response.
--- Explicitly distinct from the cursor-active request highlight.
---@param bufnr integer
function M.render_displayed(bufnr)
  if not Utils.is_http_document(bufnr) then
    return
  end
  vim.api.nvim_buf_clear_namespace(bufnr, displayed_ns_id, 0, -1)

  local cfg = Config.get()
  local doc_cfg = (cfg.ui and cfg.ui.document) or {}
  if doc_cfg.highlight_active_request == false then
    return
  end

  if not Session.is_showing_response(false) then
    return
  end

  local resp = Session.get_selected()
  if not resp or not resp.request_ref then
    return
  end

  local buf_source_key = RequestId.source_for_buffer(bufnr)
  if not RequestId.same_source({ source_key = buf_source_key, bufnr = bufnr }, resp.request_ref) then
    return
  end

  local lines = vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
  local blocks = Document.parse_document(lines)
  local runnable = {}
  for _, b in ipairs(blocks) do
    if not b.is_shared then
      table.insert(runnable, b)
    end
  end

  -- Locate the block matching the displayed response's request_ref
  local matched_block = nil
  for _, b in ipairs(runnable) do
    local ref = RequestId.from_block(b, bufnr, runnable)
    if ref.fingerprint == resp.request_ref.fingerprint and (ref.same_fp_index or 1) == (resp.request_ref.same_fp_index or 1) then
      matched_block = b
      break
    end
  end
  if not matched_block and resp.request_ref.explicit_name then
    for _, b in ipairs(runnable) do
      if b.explicit_name == resp.request_ref.explicit_name then
        matched_block = b
        break
      end
    end
  end

  if not matched_block then
    return
  end

  local row = matched_block.start_line - 1
  if row >= 0 and row < #lines then
    pcall(vim.api.nvim_buf_set_extmark, bufnr, displayed_ns_id, row, 0, {
      sign_text = Format.symbol("displayed"),
      sign_hl_group = "NuntioDisplayedRequest",
      priority = 45,
    })
  end
end

--- Refresh displayed-response markers across all loaded HTTP buffers
function M.refresh_displayed()
  for _, bufnr in ipairs(vim.api.nvim_list_bufs()) do
    if vim.api.nvim_buf_is_loaded(bufnr) and Utils.is_http_document(bufnr) then
      M.render_displayed(bufnr)
    end
  end
end

--- Highlight `###` request section headings with foreground priority above Tree-sitter `@comment`
--- so request boundaries stand out cleanly from regular `#` comments without full-line background bars.
--- Only the active request heading receives a subtle line highlight (in `render_active`).
---@param bufnr integer
---@param lines string[]
local function render_section_headings(bufnr, lines)
  vim.api.nvim_buf_clear_namespace(bufnr, section_ns_id, 0, -1)

  for lnum = 0, #lines - 1 do
    local text = lines[lnum + 1]
    local hash_start, hash_end = text:find("^%s*###")
    if hash_start then
      local is_shared = text:match("^%s*###%s+[Ss]hared") ~= nil

      -- Distinct `###` marker highlight (overrides tree-sitter @comment priority 100)
      pcall(vim.api.nvim_buf_set_extmark, bufnr, section_ns_id, lnum, hash_start - 1, {
        end_col = hash_end,
        hl_group = is_shared and "NuntioSharedDelimiter" or "NuntioDividerIcon",
        priority = 130,
      })

      -- Distinct request heading title highlight
      if #text > hash_end then
        pcall(vim.api.nvim_buf_set_extmark, bufnr, section_ns_id, lnum, hash_end, {
          end_col = #text,
          hl_group = is_shared and "NuntioSharedKeyword" or "NuntioDividerText",
          priority = 130,
        })
      end
    end
  end
end

--- Render document extmarks (section headings, syntax fixes, optional separators, active & displayed indicators)
---@param bufnr? integer
function M.render(bufnr)
  bufnr = bufnr or vim.api.nvim_get_current_buf()
  if not Utils.is_http_document(bufnr) then
    return
  end

  Highlights.setup()
  local lines = vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
  render_section_headings(bufnr, lines)
  render_syntax_extmarks(bufnr, lines)
  render_separators(bufnr, lines)
  M.render_active(bufnr, true)
  M.render_displayed(bufnr)
end

--- Clear all divider and decoration extmarks on a buffer
---@param bufnr? integer
function M.clear(bufnr)
  bufnr = bufnr or vim.api.nvim_get_current_buf()
  if bufnr and vim.api.nvim_buf_is_valid(bufnr) then
    vim.api.nvim_buf_clear_namespace(bufnr, ns_id, 0, -1)
    vim.api.nvim_buf_clear_namespace(bufnr, header_ns_id, 0, -1)
    vim.api.nvim_buf_clear_namespace(bufnr, section_ns_id, 0, -1)
    vim.api.nvim_buf_clear_namespace(bufnr, active_ns_id, 0, -1)
    vim.api.nvim_buf_clear_namespace(bufnr, displayed_ns_id, 0, -1)
    last_active_line_by_buf[bufnr] = nil
  end
end

--- Setup autocmds to keep HTTP document decorations in sync
function M.setup()
  local group = vim.api.nvim_create_augroup("nuntio_dividers", { clear = true })

  vim.api.nvim_create_autocmd({ "FileType", "BufEnter", "BufWinEnter", "TextChanged", "TextChangedI" }, {
    group = group,
    callback = function(args)
      if Utils.is_http_document(args.buf) then
        vim.schedule(function()
          if Utils.is_http_document(args.buf) then
            M.render(args.buf)
          end
        end)
      end
    end,
  })

  vim.api.nvim_create_autocmd("CursorMoved", {
    group = group,
    callback = function(args)
      if Utils.is_http_document(args.buf) then
        M.render_active(args.buf, false)
      end
    end,
  })

  vim.api.nvim_create_autocmd("BufWipeout", {
    group = group,
    callback = function(args)
      last_active_line_by_buf[args.buf] = nil
    end,
  })

  -- Refresh any currently open HTTP buffers
  for _, bufnr in ipairs(vim.api.nvim_list_bufs()) do
    if vim.api.nvim_buf_is_loaded(bufnr) and Utils.is_http_document(bufnr) then
      M.render(bufnr)
    end
  end
end

return M
