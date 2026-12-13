local Config = require("nuntio.config")
local Format = require("nuntio.ui.format")
local Grpc = require("nuntio.grpc")
local Highlights = require("nuntio.ui.highlights")

local M = {}

local ns_id = vim.api.nvim_create_namespace("nuntio_inlay")

--- Check whether inline execution status is enabled
---@return boolean
local function is_enabled()
  local cfg = Config.get()
  if cfg.ui and cfg.ui.document and cfg.ui.document.execution_status == false then
    return false
  end
  if cfg.inlay_icons == false then
    return false
  end
  return true
end

--- Choose extmark position: right_align on `###` headings, eol elsewhere
---@param bufnr integer
---@param line_nr integer 1-based line number
---@return "right_align"|"eol"
local function virt_pos_for(bufnr, line_nr)
  local line = vim.api.nvim_buf_get_lines(bufnr, line_nr - 1, line_nr, false)[1] or ""
  if line:match("^%s*###") then
    return "right_align"
  end
  return "eol"
end

--- Check if an inlay status extmark is currently placed on a 0-based line
---@param bufnr integer
---@param lnum_0 integer
---@return boolean
function M.has_status_on_line(bufnr, lnum_0)
  if not bufnr or not vim.api.nvim_buf_is_valid(bufnr) then
    return false
  end
  local marks = vim.api.nvim_buf_get_extmarks(bufnr, ns_id, { lnum_0, 0 }, { lnum_0, -1 }, {})
  return #marks > 0
end

--- Set loading indicator on a buffer line
---@param bufnr integer
---@param line_nr integer 1-based line number
function M.set_loading(bufnr, line_nr)
  if not is_enabled() or not bufnr or not vim.api.nvim_buf_is_valid(bufnr) then
    return
  end
  pcall(vim.api.nvim_buf_clear_namespace, bufnr, ns_id, line_nr - 1, line_nr)

  local sym = Format.symbol("loading")
  pcall(vim.api.nvim_buf_set_extmark, bufnr, ns_id, line_nr - 1, 0, {
    virt_text = { { " " .. sym .. " sending", "NuntioInlayLoading" } },
    virt_text_pos = virt_pos_for(bufnr, line_nr),
    hl_mode = "combine",
  })
end

--- Set completed indicator with distinct semantic colors for status vs assertions.
--- Example: `200 · 42ms`, `404 · 2.60s · ✔ 1/1`, or `gRPC OK (0) · 18ms · ✔ 2/2`
---@param bufnr integer
---@param line_nr integer 1-based line number
---@param status number Status code
---@param duration_ms number Duration in milliseconds
---@param assertions? NuntioAssertionSummary
---@param resp? NuntioStoredResponse Optional response for protocol-aware status display
function M.set_done(bufnr, line_nr, status, duration_ms, assertions, resp)
  if not is_enabled() or not bufnr or not vim.api.nvim_buf_is_valid(bufnr) then
    return
  end
  pcall(vim.api.nvim_buf_clear_namespace, bufnr, ns_id, line_nr - 1, line_nr)

  local sep = Format.symbol("sep")
  local is_grpc = resp and Grpc.is_grpc(resp)
  local status_hl = is_grpc and Highlights.get_response_status_hl(resp) or Highlights.get_status_hl(status)
  local s_icon = is_grpc and Format.status_icon(resp) or Format.status_icon(status)
  local status_label = is_grpc and Format.format_status(resp, false) or tostring(status)
  local time_str = Format.metric_prefix("duration") .. Format.format_duration(duration_ms)

  local chunks = {
    { " " .. s_icon .. status_label, status_hl },
    { sep .. time_str, "NuntioInlayMeta" },
  }

  if assertions and assertions.total > 0 then
    local ok = assertions.failed == 0
    local sym = ok and Format.symbol("ok") or Format.symbol("fail")
    local assert_hl = ok and "NuntioAssertPass" or "NuntioAssertFail"
    table.insert(chunks, { sep, "NuntioInlayMeta" })
    table.insert(chunks, { string.format("%s %d/%d", sym, assertions.passed, assertions.total), assert_hl })
  end

  pcall(vim.api.nvim_buf_set_extmark, bufnr, ns_id, line_nr - 1, 0, {
    virt_text = chunks,
    virt_text_pos = virt_pos_for(bufnr, line_nr),
    hl_mode = "combine",
  })
end

--- Set transport error indicator (distinct from HTTP 4xx/5xx responses)
---@param bufnr integer
---@param line_nr integer 1-based line number
---@param err_msg string
function M.set_error(bufnr, line_nr, err_msg)
  if not is_enabled() or not bufnr or not vim.api.nvim_buf_is_valid(bufnr) then
    return
  end
  pcall(vim.api.nvim_buf_clear_namespace, bufnr, ns_id, line_nr - 1, line_nr)

  local sym = Format.symbol("fail")
  local short_err = Format.truncate_display((err_msg or "request failed"):gsub("\n.*", ""), 38)
  pcall(vim.api.nvim_buf_set_extmark, bufnr, ns_id, line_nr - 1, 0, {
    virt_text = {
      { " " .. sym .. " ", "NuntioStatusError" },
      { short_err, "NuntioStatusError" },
    },
    virt_text_pos = virt_pos_for(bufnr, line_nr),
    hl_mode = "combine",
  })
end

--- Set an arbitrary label on a request line (used for load test progress and summary)
---@param bufnr integer
---@param line_nr integer 1-based line number
---@param text string
---@param hl string
function M.set_text(bufnr, line_nr, text, hl)
  if not is_enabled() or not bufnr or not vim.api.nvim_buf_is_valid(bufnr) then
    return
  end
  pcall(vim.api.nvim_buf_clear_namespace, bufnr, ns_id, line_nr - 1, line_nr)
  pcall(vim.api.nvim_buf_set_extmark, bufnr, ns_id, line_nr - 1, 0, {
    virt_text = { { text, hl } },
    virt_text_pos = virt_pos_for(bufnr, line_nr),
    hl_mode = "combine",
  })
end

--- Clear inlays in a buffer
---@param bufnr integer
function M.clear(bufnr)
  if bufnr and vim.api.nvim_buf_is_valid(bufnr) then
    pcall(vim.api.nvim_buf_clear_namespace, bufnr, ns_id, 0, -1)
  end
end

return M
