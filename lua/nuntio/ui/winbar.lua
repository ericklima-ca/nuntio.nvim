local Config = require("nuntio.config")
local Format = require("nuntio.ui.format")
local Highlights = require("nuntio.ui.highlights")
local Session = require("nuntio.ui.session")
local Store = require("nuntio.store")

local M = {}

M.panes = {
  { id = "body", label = "Body", click = "v:lua.NuntioWinbarClick_body" },
  { id = "headers", label = "Headers", click = "v:lua.NuntioWinbarClick_headers" },
  { id = "headers_body", label = "All", click = "v:lua.NuntioWinbarClick_overview" },
  { id = "chain", label = "Chain", click = "v:lua.NuntioWinbarClick_chain", req_chain = true },
  { id = "tests", label = "Tests", click = "v:lua.NuntioWinbarClick_tests", req_tests = true },
  { id = "stats", label = "Stats", click = "v:lua.NuntioWinbarClick_stats" },
  { id = "verbose", label = "Raw", click = "v:lua.NuntioWinbarClick_raw" },
}

-- Global click handlers for mouse support
_G.NuntioWinbarClick_body = function() require("nuntio.ui.view").switch_view("body") end
_G.NuntioWinbarClick_headers = function() require("nuntio.ui.view").switch_view("headers") end
_G.NuntioWinbarClick_overview = function() require("nuntio.ui.view").switch_view("headers_body") end
_G.NuntioWinbarClick_chain = function() require("nuntio.ui.view").switch_view("chain") end
_G.NuntioWinbarClick_tests = function() require("nuntio.ui.view").switch_view("tests") end
_G.NuntioWinbarClick_stats = function() require("nuntio.ui.view").switch_view("stats") end
_G.NuntioWinbarClick_raw = function() require("nuntio.ui.view").switch_view("verbose") end
_G.NuntioWinbarClick_history = function() require("nuntio.ui.history").open() end
_G.NuntioWinbarClick_help = function() require("nuntio.ui.help").open("response") end

--- Return applicable pane descriptors for a response.
---@param resp? NuntioStoredResponse
---@return table[]
function M.applicable_panes(resp)
  local has_chain = resp and resp.chain and resp.chain.total and resp.chain.total > 1
  local has_exports = resp and resp.exported_vars and next(resp.exported_vars) ~= nil
  local show_chain = has_chain or has_exports
  local has_tests = resp and resp.assertions ~= nil and resp.assertions.total > 0

  local list = {}
  for _, p in ipairs(M.panes) do
    if (not p.req_chain or show_chain) and (not p.req_tests or has_tests) then
      table.insert(list, p)
    end
  end
  return list
end

--- Render a single clickable tab segment with optional icon prefix and semantic highlight.
---@param pane table
---@param is_active boolean
---@param show_icon? boolean
---@return string
local function render_tab(pane, is_active, show_icon)
  local hl = is_active and "NuntioWinbarActive" or "NuntioWinbarInactive"
  local icon = show_icon and Format.tab_icon(pane.id) or ""
  return string.format("%%@%s@%%#%s#%s%s%%*%%X", pane.click, hl, Format.escape_statusline(icon), pane.label)
end

--- Build the right-hand metadata segment at a chosen verbosity level.
--- Levels: "full" | "medium" | "compact" | "minimal"
---@param resp? NuntioStoredResponse
---@param level "full"|"medium"|"compact"|"minimal"
---@param max_filter_cells integer
---@param wb_cfg NuntioUIWinbarConfig
---@return string
local function render_meta(resp, level, max_filter_cells, wb_cfg)
  if not resp then
    return ""
  end

  local sep_raw = Format.symbol("sep")
  local sep = "%#NuntioWinbarSep#" .. Format.escape_statusline(sep_raw) .. "%*"
  local chunks = {}

  -- Active filter badge (per-response scoped via Session)
  local filter_expr = Session.get_filter(resp)
  if filter_expr and filter_expr ~= "" and level ~= "minimal" and max_filter_cells >= 8 then
    local prefix = Format.symbol("filter") .. " "
    local expr_budget = math.max(4, max_filter_cells - vim.fn.strdisplaywidth(prefix))
    local short_expr = Format.truncate_display(filter_expr, expr_budget)
    table.insert(chunks, "%#NuntioWinbarFilter#" .. Format.escape_statusline(prefix .. short_expr) .. "%*")
  end

  -- Assertion outcome (distinct from HTTP status)
  local tests = resp.assertions
  if tests and tests.total > 0 and level ~= "minimal" then
    local ok = tests.failed == 0
    local sym = ok and Format.symbol("ok") or Format.symbol("fail")
    local hl = ok and "NuntioAssertPass" or "NuntioAssertFail"
    table.insert(chunks, string.format("%%#%s#%s %d/%d%%*", hl, Format.escape_statusline(sym), tests.passed, tests.total))
  end

  -- Chain step indicator (only in full/medium when multi-step chain)
  if level == "full" and resp.chain and resp.chain.total and resp.chain.total > 1 then
    local cp = Format.metric_prefix("chain")
    table.insert(chunks, string.format("%%#NuntioWinbarMeta#%s%d/%d%%*", Format.escape_statusline(cp), resp.chain.step or 1, resp.chain.total))
  end

  -- History position (when enabled by detailed preset or explicit option)
  if level == "full" and wb_cfg.show_history_position and #Store.history > 1 then
    local idx = Store.index_of(resp)
    if idx then
      local hp = Format.metric_prefix("history")
      table.insert(chunks, string.format("%%#NuntioWinbarMeta#%s[%d/%d]%%*", Format.escape_statusline(hp), idx, #Store.history))
    end
  end

  -- Environment (when enabled by detailed preset or explicit option)
  if level == "full" and wb_cfg.show_env and resp.env and resp.env ~= "" then
    local ep = Format.metric_prefix("env")
    table.insert(chunks, "%#NuntioWinbarMeta#" .. Format.escape_statusline(ep .. resp.env) .. "%*")
  end

  -- Protocol-aware Status (HTTP status code or gRPC status name/code)
  if wb_cfg.show_status ~= false then
    local status_hl = Highlights.get_response_status_hl(resp)
    local s_icon = (level == "full" or level == "medium") and Format.status_icon(resp) or ""
    local status_str = s_icon .. Format.format_status(resp, level ~= "full")
    table.insert(chunks, string.format("%%#%s#%s%%*", status_hl, Format.escape_statusline(status_str)))
  end

  -- Latency duration
  if wb_cfg.show_duration ~= false and level ~= "minimal" and resp.time ~= nil then
    local dp = level == "full" and Format.metric_prefix("duration") or ""
    local dur_str = dp .. Format.format_duration(resp.time)
    table.insert(chunks, "%#NuntioWinbarMeta#" .. Format.escape_statusline(dur_str) .. "%*")
  end

  -- Payload size
  if wb_cfg.show_size ~= false and level == "full" and not wb_cfg.compact then
    local sp = Format.metric_prefix("size")
    local size_str = sp .. Format.format_bytes(Format.response_size(resp))
    table.insert(chunks, "%#NuntioWinbarMeta#" .. Format.escape_statusline(size_str) .. "%*")
  end

  return table.concat(chunks, sep)
end

--- Build compact tab strip showing primary tabs + guaranteed active tab + overflow ellipsis.
---@param panes table[]
---@param active_id string
---@param active_idx integer
---@param budget integer
---@return string|nil
local function render_compact_tabs(panes, active_id, active_idx, budget)
  local active_pane = panes[active_idx] or panes[1]
  local ellipsis = "%#NuntioWinbarInactive#" .. Format.escape_statusline(Format.symbol("ellipsis")) .. "%*"

  -- Priority order: always include active pane; then Body, Headers, Tests/Chain, Stats
  local picked = {}
  local picked_set = {}
  local function try_add(p)
    if not p or picked_set[p.id] then return end
    picked_set[p.id] = true
    table.insert(picked, p)
  end

  try_add(active_pane)
  for _, pref in ipairs({ "body", "headers", "tests", "chain", "stats", "headers_body", "verbose" }) do
    for _, p in ipairs(panes) do
      if p.id == pref then
        try_add(p)
        break
      end
    end
  end

  -- Preserve canonical tab ordering for whichever subset fits
  local function build_subset(count)
    local allowed = {}
    for i = 1, count do
      allowed[picked[i].id] = true
    end
    local ordered = {}
    for _, p in ipairs(panes) do
      if allowed[p.id] then
        table.insert(ordered, render_tab(p, p.id == active_id))
      end
    end
    if count < #panes then
      table.insert(ordered, ellipsis)
    end
    return table.concat(ordered, "  ")
  end

  for count = #panes - 1, 2, -1 do
    local candidate = build_subset(count)
    if Format.display_width(candidate) <= budget then
      return candidate
    end
  end

  return nil
end

--- Render a narrow left indicator that ALWAYS keeps the active view identifiable (e.g. "Body 1/5").
---@param panes table[]
---@param active_idx integer
---@param budget integer
---@return string
local function render_narrow_active(panes, active_idx, budget)
  local active_pane = panes[active_idx] or panes[1]
  local counter = string.format(" %d/%d", active_idx, #panes)
  local full_label = active_pane.label .. counter
  if Format.display_width(full_label) <= budget then
    return string.format("%%@%s@%%#NuntioWinbarActive#%s%%*%%#NuntioWinbarMeta#%s%%*%%X",
      active_pane.click,
      Format.escape_statusline(active_pane.label),
      counter)
  end

  local short_label = Format.truncate_display(active_pane.label, math.max(1, budget))
  return string.format("%%@%s@%%#NuntioWinbarActive#%s%%*%%X",
    active_pane.click,
    Format.escape_statusline(short_label))
end

--- Render a width-aware, colorscheme-native response winbar string.
--- Uses display-cell width (`strdisplaywidth`) so Unicode, multibyte characters,
--- narrow splits, and long filters never clip the active view.
---@param active_id string
---@param resp? NuntioStoredResponse
---@param width? integer Actual response window width in display cells
---@return string
function M.render(active_id, resp, width)
  local cfg = Config.get()
  local wb_cfg = (cfg.ui and type(cfg.ui.winbar) == "table" and cfg.ui.winbar) or {}

  local win_w = width
  if not win_w or win_w <= 0 then
    local win = Session.state.winid
    if win and vim.api.nvim_win_is_valid(win) then
      win_w = vim.api.nvim_win_get_width(win)
    else
      win_w = vim.o.columns
    end
  end

  local panes = M.applicable_panes(resp)
  local active_idx = 1
  for i, p in ipairs(panes) do
    if p.id == active_id then
      active_idx = i
      break
    end
  end

  -- Padding: 1 leading space + 1 trailing space + at least 2 cells gap between left and right
  local inner_w = math.max(8, win_w - 2)
  local min_gap = 2

  -- Full tab list (with optional icons if "emoji" or "nerd" style is active)
  local has_tab_icons = Format.icon_style() == "emoji" or Format.icon_style() == "nerd"
  local full_icon_parts = {}
  local full_plain_parts = {}
  for _, p in ipairs(panes) do
    if has_tab_icons then
      table.insert(full_icon_parts, render_tab(p, p.id == active_id, true))
    end
    table.insert(full_plain_parts, render_tab(p, p.id == active_id, false))
  end
  local full_tabs_icons = has_tab_icons and table.concat(full_icon_parts, "  ") or nil
  local full_tabs = table.concat(full_plain_parts, "   ")
  local full_tabs_compact_sep = table.concat(full_plain_parts, "  ")

  -- If responsive mode is explicitly disabled, return full tabs + full meta directly
  if wb_cfg.responsive == false then
    local left = full_tabs_icons or full_tabs
    local right = render_meta(resp, "full", 24, wb_cfg)
    if right == "" then
      return " " .. left .. " "
    end
    return " " .. left .. "%=" .. right .. " "
  end

  -- Tier 1 (Wide): Full tabs (preferring icon tabs when enabled and space allows) + full metadata
  if not wb_cfg.compact then
    local right_full = render_meta(resp, "full", math.min(28, math.floor(inner_w * 0.3)), wb_cfg)
    local rw = Format.display_width(right_full)
    if full_tabs_icons and Format.display_width(full_tabs_icons) + (rw > 0 and (rw + min_gap) or 0) <= inner_w then
      if rw == 0 then
        return " " .. full_tabs_icons .. " "
      end
      return " " .. full_tabs_icons .. "%=" .. right_full .. " "
    end

    if Format.display_width(full_tabs) + (rw > 0 and (rw + min_gap) or 0) <= inner_w then
      if rw == 0 then
        return " " .. full_tabs .. " "
      end
      return " " .. full_tabs .. "%=" .. right_full .. " "
    end

    -- Try tighter 2-space tab separation before stepping down metadata
    if Format.display_width(full_tabs_compact_sep) + (rw > 0 and (rw + min_gap) or 0) <= inner_w then
      if rw == 0 then
        return " " .. full_tabs_compact_sep .. " "
      end
      return " " .. full_tabs_compact_sep .. "%=" .. right_full .. " "
    end
  end

  -- Tier 2 (Medium): Full tabs (with icons if they fit, otherwise plain) + medium metadata
  local right_med = render_meta(resp, "medium", math.min(18, math.floor(inner_w * 0.25)), wb_cfg)
  local rw_med = Format.display_width(right_med)
  if full_tabs_icons and not wb_cfg.compact and Format.display_width(full_tabs_icons) + (rw_med > 0 and (rw_med + min_gap) or 0) <= inner_w then
    if rw_med == 0 then
      return " " .. full_tabs_icons .. " "
    end
    return " " .. full_tabs_icons .. "%=" .. right_med .. " "
  end
  if Format.display_width(full_tabs_compact_sep) + (rw_med > 0 and (rw_med + min_gap) or 0) <= inner_w then
    if rw_med == 0 then
      return " " .. full_tabs_compact_sep .. " "
    end
    return " " .. full_tabs_compact_sep .. "%=" .. right_med .. " "
  end

  -- Tier 3 (Compact): Prioritized tab subset (active guaranteed) + compact metadata
  local right_cmp = render_meta(resp, "compact", math.min(14, math.floor(inner_w * 0.25)), wb_cfg)
  local rw_cmp = Format.display_width(right_cmp)
  local left_budget_cmp = inner_w - (rw_cmp > 0 and (rw_cmp + min_gap) or 0)
  if left_budget_cmp >= 12 then
    local compact_tabs = render_compact_tabs(panes, active_id, active_idx, left_budget_cmp)
    if compact_tabs then
      if rw_cmp == 0 then
        return " " .. compact_tabs .. " "
      end
      return " " .. compact_tabs .. "%=" .. right_cmp .. " "
    end
  end

  -- Tier 4 (Narrow): Active tab + index (e.g. "Body 1/5") + compact metadata (e.g. "200 · 42ms")
  if left_budget_cmp >= 6 then
    local narrow_left = render_narrow_active(panes, active_idx, left_budget_cmp)
    if rw_cmp == 0 then
      return " " .. narrow_left .. " "
    end
    return " " .. narrow_left .. "%=" .. right_cmp .. " "
  end

  -- Tier 5 (Ultra-narrow): Active tab + minimal status only (active view NEVER disappears)
  local right_min = render_meta(resp, "minimal", 0, wb_cfg)
  local rw_min = Format.display_width(right_min)
  local left_budget_min = math.max(4, inner_w - (rw_min > 0 and (rw_min + 1) or 0))
  local ultra_left = render_narrow_active(panes, active_idx, left_budget_min)
  if rw_min > 0 and Format.display_width(ultra_left) + rw_min + 1 <= inner_w then
    return " " .. ultra_left .. "%=" .. right_min .. " "
  end
  return " " .. ultra_left .. " "
end

return M
