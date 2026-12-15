local Grpc = require("nuntio.grpc")

local M = {}

local ns_id = nil
local autocmd_registered = false

--- Get or create the nuntio highlight namespace
---@return integer
function M.get_namespace()
  if not ns_id then
    ns_id = vim.api.nvim_create_namespace("nuntio_ui")
  end
  return ns_id
end

--- Define colorscheme-compatible semantic highlight groups using native Neovim links.
--- All groups use `default = true` so user and colorscheme overrides are always preserved.
local function apply_highlights()
  local function set_hl(name, opts)
    opts.default = true
    vim.api.nvim_set_hl(0, name, opts)
  end

  local special_hl = vim.api.nvim_get_hl(0, { name = "Special", link = false })
  local normal_hl = vim.api.nvim_get_hl(0, { name = "Normal", link = false })

  -- HTTP Methods (semantic links, compatible with dark/light/transparent themes)
  set_hl("NuntioMethodGet", { link = "DiagnosticOk" })
  set_hl("NuntioMethodPost", { link = "Function" })
  set_hl("NuntioMethodPut", { link = "DiagnosticWarn" })
  set_hl("NuntioMethodPatch", { link = "Special" })
  set_hl("NuntioMethodDelete", { link = "DiagnosticError" })
  set_hl("NuntioMethodHead", { link = "DiagnosticInfo" })
  set_hl("NuntioMethodOptions", { link = "Type" })
  if special_hl.fg or special_hl.ctermfg then
    set_hl("NuntioMethodGrpc", {
      fg = special_hl.fg,
      ctermfg = special_hl.ctermfg,
      bold = true,
      nocombine = true,
    })
  else
    set_hl("NuntioMethodGrpc", { link = "Special" })
  end

  -- HTTP Status Classes (distinct from assertion outcomes)
  set_hl("NuntioStatus1xx", { link = "DiagnosticInfo" })
  set_hl("NuntioStatus2xx", { link = "DiagnosticOk" })
  set_hl("NuntioStatus3xx", { link = "DiagnosticInfo" })
  set_hl("NuntioStatus4xx", { link = "DiagnosticWarn" })
  set_hl("NuntioStatus5xx", { link = "DiagnosticError" })
  set_hl("NuntioStatusError", { link = "DiagnosticError" })

  -- Assertion Outcomes (explicitly separated from HTTP status classes)
  set_hl("NuntioAssertPass", { link = "DiagnosticOk" })
  set_hl("NuntioAssertFail", { link = "DiagnosticError" })

  -- Latency & Metrics
  set_hl("NuntioLatencyFast", { link = "DiagnosticOk" })
  set_hl("NuntioLatencyMed", { link = "DiagnosticWarn" })
  set_hl("NuntioLatencySlow", { link = "DiagnosticError" })

  -- Response Window Chrome (Winbar, Header, Statusline)
  set_hl("NuntioWinbar", { link = "WinBar" })
  set_hl("NuntioWinbarActive", { link = "Title" })
  set_hl("NuntioWinbarInactive", { link = "Comment" })
  set_hl("NuntioWinbarSep", { link = "Comment" })
  set_hl("NuntioWinbarMeta", { link = "Comment" })
  set_hl("NuntioWinbarFilter", { link = "DiagnosticWarn" })
  set_hl("NuntioWinbarKey", { link = "Identifier" })
  set_hl("NuntioWinbarHint", { link = "Comment" })
  set_hl("NuntioResponseTitle", { link = "Title" })
  set_hl("NuntioResponseSection", { link = "Title" })
  set_hl("NuntioResponseEndpoint", { link = "Comment" })
  set_hl("NuntioResponseRule", { link = "FloatBorder" })
  set_hl("NuntioResponseNotice", { link = "DiagnosticInfo" })
  set_hl("NuntioStatusline", { link = "StatusLine" })
  set_hl("NuntioStatuslineMuted", { link = "Comment" })

  -- Document Decorations & Active/Displayed Indicators
  local title_hl = vim.api.nvim_get_hl(0, { name = "Title", link = false })
  local cl_hl = vim.api.nvim_get_hl(0, { name = "CursorLine", link = false })

  set_hl("NuntioBannerUrl", { link = "Comment" })
  set_hl("NuntioBannerDivider", { link = "FloatBorder" })
  set_hl("NuntioBannerDoubleDivider", { link = "FloatBorder" })
  set_hl("NuntioDivider", { link = "NonText" })
  if title_hl.fg then
    set_hl("NuntioDividerText", { fg = title_hl.fg, bold = true, nocombine = true })
  else
    set_hl("NuntioDividerText", { link = "Title" })
  end
  if special_hl.fg then
    set_hl("NuntioDividerIcon", { fg = special_hl.fg, bold = true, nocombine = true })
  else
    set_hl("NuntioDividerIcon", { link = "Special" })
  end
  -- Inactive request headings stay foreground-only; only the cursor-active request heading uses CursorLine bg
  set_hl("NuntioSectionLine", {})
  if cl_hl.bg then
    set_hl("NuntioActiveSectionLine", { bg = cl_hl.bg })
  else
    set_hl("NuntioActiveSectionLine", {})
  end
  set_hl("NuntioRunHint", { link = "Comment" })
  set_hl("NuntioActiveRequest", { link = "Title" })
  set_hl("NuntioDisplayedRequest", { link = "DiagnosticInfo" })
  set_hl("NuntioInlayLoading", { link = "Comment" })
  set_hl("NuntioInlayMeta", { link = "Comment" })

  -- Semantic Badges (no hardcoded dark backgrounds)
  set_hl("NuntioBadge", { link = "Comment" })
  set_hl("NuntioBadgeGreen", { link = "DiagnosticOk" })
  set_hl("NuntioBadgeBlue", { link = "DiagnosticInfo" })
  set_hl("NuntioBadgePurple", { link = "Special" })
  set_hl("NuntioBadgeAmber", { link = "DiagnosticWarn" })
  set_hl("NuntioBadgeRed", { link = "DiagnosticError" })

  -- Headers & Syntax Fixes (inherit active colorscheme colors; nocombine prevents underline leaks)
  local c_hl = vim.api.nvim_get_hl(0, { name = "@constant", link = false })
  if not c_hl.fg then
    c_hl = vim.api.nvim_get_hl(0, { name = "Constant", link = false })
  end
  local s_hl = vim.api.nvim_get_hl(0, { name = "@string", link = false })
  if not s_hl.fg then
    s_hl = vim.api.nvim_get_hl(0, { name = "String", link = false })
  end
  local d_hl = vim.api.nvim_get_hl(0, { name = "@punctuation.delimiter", link = false })
  if not d_hl.fg then
    d_hl = vim.api.nvim_get_hl(0, { name = "Delimiter", link = false })
  end

  if c_hl.fg then
    set_hl("NuntioHeaderKey", { fg = c_hl.fg, bold = c_hl.bold, nocombine = true })
  else
    set_hl("NuntioHeaderKey", { link = "Constant" })
  end
  if s_hl.fg then
    set_hl("NuntioHeaderVal", { fg = s_hl.fg, nocombine = true })
  else
    set_hl("NuntioHeaderVal", { link = "String" })
  end
  if d_hl.fg then
    set_hl("NuntioHeaderDelim", { fg = d_hl.fg, nocombine = true })
  else
    set_hl("NuntioHeaderDelim", { link = "Delimiter" })
  end

  if normal_hl.fg or normal_hl.ctermfg then
    set_hl("NuntioSyntaxReset", {
      fg = normal_hl.fg,
      ctermfg = normal_hl.ctermfg,
      nocombine = true,
    })
  else
    set_hl("NuntioSyntaxReset", { nocombine = true })
  end

  local u_hl = vim.api.nvim_get_hl(0, { name = "@string.special.url", link = false })
  if not u_hl.fg and not u_hl.ctermfg then
    u_hl = vim.api.nvim_get_hl(0, { name = "Underlined", link = false })
  end

  set_hl("NuntioDocVar", { link = "Identifier" })
  set_hl("NuntioMetadataTag", { link = "SpecialComment" })
  if special_hl.fg or special_hl.ctermfg then
    set_hl("NuntioVariable", {
      fg = special_hl.fg,
      ctermfg = special_hl.ctermfg,
      nocombine = true,
    })
  else
    set_hl("NuntioVariable", { link = "Special" })
  end
  if u_hl.fg or u_hl.ctermfg then
    set_hl("NuntioUrl", {
      fg = u_hl.fg,
      ctermfg = u_hl.ctermfg,
      underline = u_hl.underline ~= false,
      nocombine = true,
    })
  else
    set_hl("NuntioUrl", { link = "Underlined" })
  end
  set_hl("NuntioOperator", { link = "Operator" })

  -- Shared Configuration Block (foreground-only, no full-line background)
  if special_hl.fg then
    set_hl("NuntioSharedDelimiter", { fg = special_hl.fg, bold = true, nocombine = true })
  else
    set_hl("NuntioSharedDelimiter", { link = "Special" })
  end
  local info_hl = vim.api.nvim_get_hl(0, { name = "DiagnosticInfo", link = false })
  if info_hl.fg then
    set_hl("NuntioSharedKeyword", { fg = info_hl.fg, bold = true, nocombine = true })
  else
    set_hl("NuntioSharedKeyword", { link = "DiagnosticInfo" })
  end
  set_hl("NuntioSharedBadge", { link = "Comment" })
  set_hl("NuntioSharedIcon", { link = "Special" })

  -- Chain & Execution Graph
  set_hl("NuntioChainNode", { link = "Title" })
  set_hl("NuntioChainEdge", { link = "Comment" })
  set_hl("NuntioChainArrow", { link = "DiagnosticInfo" })
  set_hl("NuntioChainVar", { link = "Identifier" })
  set_hl("NuntioChainVal", { link = "String" })
  set_hl("NuntioChainSummary", { link = "Title" })

  -- Pickers, Help, JSON Explorer, Assertion Generator & OpenAPI
  set_hl("NuntioPickerSelected", { link = "Title" })
  set_hl("NuntioPickerMatch", { link = "Search" })
  set_hl("NuntioHelpTitle", { link = "Title" })
  set_hl("NuntioHelpSection", { link = "Identifier" })
  set_hl("NuntioHelpKey", { link = "Special" })
  set_hl("NuntioHelpDesc", { link = "Normal" })
  set_hl("NuntioExplorerPath", { link = "Special" })
  set_hl("NuntioExplorerType", { link = "Type" })
  set_hl("NuntioExplorerKey", { link = "Identifier" })
  set_hl("NuntioTag", { link = "Title" })
  set_hl("NuntioDeprecated", { link = "DiagnosticWarn" })
  set_hl("NuntioRequired", { link = "DiagnosticError" })
  set_hl("NuntioCheckboxChecked", { link = "DiagnosticOk" })
  set_hl("NuntioCheckboxUnchecked", { link = "Comment" })
end

--- Initialize all highlight groups and keep them synced across colorscheme changes
function M.setup()
  apply_highlights()

  if not autocmd_registered then
    autocmd_registered = true
    local group = vim.api.nvim_create_augroup("NuntioHighlights", { clear = true })
    vim.api.nvim_create_autocmd("ColorScheme", {
      group = group,
      callback = function()
        apply_highlights()
      end,
    })
  end
end

--- Get method highlight group
---@param method string
---@return string
function M.get_method_hl(method)
  local m = (method or ""):upper()
  if m == "GET" then return "NuntioMethodGet"
  elseif m == "POST" then return "NuntioMethodPost"
  elseif m == "PUT" then return "NuntioMethodPut"
  elseif m == "PATCH" then return "NuntioMethodPatch"
  elseif m == "DELETE" then return "NuntioMethodDelete"
  elseif m == "HEAD" then return "NuntioMethodHead"
  elseif m == "OPTIONS" then return "NuntioMethodOptions"
  elseif m == "GRPC" then return "NuntioMethodGrpc"
  end
  return "NuntioMethodPost"
end

--- Get protocol-aware status highlight group for a stored response.
---@param resp? table
---@return string
function M.get_response_status_hl(resp)
  if Grpc.is_grpc(resp) then
    if resp.stream and resp.stream.state == "open" then
      return "NuntioStatus1xx"
    end
    local code = resp.grpc_status ~= nil and resp.grpc_status or resp.status
    if tonumber(code) == 0 then
      return "NuntioStatus2xx"
    end
    return "NuntioStatusError"
  end
  return M.get_status_hl(resp and resp.status or 0)
end

--- Get HTTP status highlight group (separate from assertion outcomes)
---@param status number
---@return string
function M.get_status_hl(status)
  status = tonumber(status) or 0
  if status >= 100 and status < 200 then
    return "NuntioStatus1xx"
  elseif status >= 200 and status < 300 then
    return "NuntioStatus2xx"
  elseif status >= 300 and status < 400 then
    return "NuntioStatus3xx"
  elseif status >= 400 and status < 500 then
    return "NuntioStatus4xx"
  elseif status >= 500 then
    return "NuntioStatus5xx"
  end
  return "NuntioStatusError"
end

--- Get latency highlight group
---@param ms number
---@return string
function M.get_latency_hl(ms)
  ms = tonumber(ms) or 0
  if ms < 200 then
    return "NuntioLatencyFast"
  elseif ms < 1000 then
    return "NuntioLatencyMed"
  end
  return "NuntioLatencySlow"
end

return M
