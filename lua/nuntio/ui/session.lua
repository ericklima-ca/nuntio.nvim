local Config = require("nuntio.config")
local Store = require("nuntio.store")

local M = {}

---@class NuntioSessionState
---@field selected_id string|nil Unique ID of currently selected response
---@field selected_ref NuntioStoredResponse|nil Direct reference fallback (e.g. unstored responses in tests)
---@field displayed_id string|nil Unique ID of currently rendered response in response buffer
---@field active_view string|nil Active presentation tab ("body"|"headers"|"headers_body"|"stats"|"verbose"|"chain"|"tests")
---@field filters table<string, string> Per-response active filter expressions keyed by response ID
---@field bufnr integer|nil Response buffer handle
---@field winid integer|nil Panel window handle (may hold response or load buffer)
---@field origin_winid integer|nil Editor window to restore focus to on close
---@field panel_mode "response"|"load"|nil What currently occupies winid
---@field dismissed_while_running boolean User explicitly closed panel while requests were in flight
---@field in_flight integer Count of currently executing requests
---@field last_render_sig string|nil Render signature to skip redundant buffer rewrites

---@type NuntioSessionState
M.state = {
  selected_id = nil,
  selected_ref = nil,
  selected_in_history = false,
  displayed_id = nil,
  active_view = nil,
  filters = {},
  bufnr = nil,
  winid = nil,
  origin_winid = nil,
  panel_mode = nil,
  dismissed_while_running = false,
  in_flight = 0,
  last_render_sig = nil,
}

--- Reset session state (useful when clearing history or in tests)
function M.reset()
  M.state.selected_id = nil
  M.state.selected_ref = nil
  M.state.selected_in_history = false
  M.state.displayed_id = nil
  M.state.filters = {}
  M.state.last_render_sig = nil
  M.state.dismissed_while_running = false
  M.state.in_flight = 0
end

--- Select a response explicitly without altering window visibility or executing HTTP.
---@param resp NuntioStoredResponse|nil
function M.select(resp)
  if not resp then
    M.state.selected_id = nil
    M.state.selected_ref = nil
    M.state.selected_in_history = false
    return
  end
  if not resp.id or resp.id == "" then
    resp.id = Store.next_id()
  end
  M.state.selected_id = resp.id
  M.state.selected_ref = resp
  M.state.selected_in_history = (Store.index_of(resp) ~= nil)
end

--- Select a response by 1-based history index.
---@param idx integer
---@return NuntioStoredResponse|nil
function M.select_index(idx)
  local resp = Store.history[idx]
  if resp then
    M.select(resp)
  end
  return resp
end

--- Resolve the currently selected response (distinct from latest executed response).
--- Falls back to the latest response in history ONLY when nothing has been selected yet
--- or the previously selected response was evicted from history.
---@return NuntioStoredResponse|nil resp
---@return integer|nil history_idx
function M.get_selected()
  if M.state.selected_id then
    local found, idx = Store.get_by_id(M.state.selected_id)
    if found then
      M.state.selected_ref = found
      return found, idx
    end
    -- If response was displayed directly without being added to Store.history
    if not M.state.selected_in_history and M.state.selected_ref and M.state.selected_ref.id == M.state.selected_id then
      return M.state.selected_ref, nil
    end
  end

  local latest = Store.get_last_response()
  if latest then
    M.select(latest)
    return latest, #Store.history
  end

  return nil, nil
end

--- Return the 1-based history index of the selected response (or 0 if none).
---@return integer
function M.get_selected_index()
  local _, idx = M.get_selected()
  return idx or 0
end

--- Get the effective view tab preference (respects ui.response.default_view).
---@return string
function M.get_active_view()
  if M.state.active_view then
    return M.state.active_view
  end
  local cfg = Config.get()
  local default_view = (cfg.ui and cfg.ui.response and cfg.ui.response.default_view) or "body"
  M.state.active_view = Config.normalize_view(default_view) or "body"
  return M.state.active_view
end

--- Set the active presentation view.
---@param view_id string
function M.set_active_view(view_id)
  local norm = Config.normalize_view(view_id)
  if norm then
    M.state.active_view = norm
  end
end

--- Get the active filter expression scoped to a specific response (defaults to selected).
---@param resp? NuntioStoredResponse
---@return string|nil
function M.get_filter(resp)
  resp = resp or M.get_selected()
  if not resp or not resp.id then
    return nil
  end
  return M.state.filters[resp.id]
end

--- Set or clear the active filter expression for a specific response (defaults to selected).
---@param query string|nil
---@param resp? NuntioStoredResponse
function M.set_filter(query, resp)
  resp = resp or M.get_selected()
  if not resp or not resp.id then
    return
  end
  if query and query ~= "" then
    M.state.filters[resp.id] = query
  else
    M.state.filters[resp.id] = nil
  end
  M.state.last_render_sig = nil
end

--- Clear filter for a specific response or the currently selected response.
---@param resp? NuntioStoredResponse
function M.clear_filter(resp)
  M.set_filter(nil, resp)
end

--- Prune filter entries whose responses are no longer in Store.history.
function M.prune_filters()
  for id in pairs(M.state.filters) do
    local found = Store.get_by_id(id)
    if not found and id ~= M.state.selected_id then
      M.state.filters[id] = nil
    end
  end
end

--- Check if the response panel window is currently valid and visible.
---@param current_tab_only? boolean
---@return boolean
function M.is_window_open(current_tab_only)
  local win = M.state.winid
  if not win or not vim.api.nvim_win_is_valid(win) then
    M.state.winid = nil
    M.state.panel_mode = nil
    return false
  end
  if current_tab_only then
    return vim.api.nvim_win_get_tabpage(win) == vim.api.nvim_get_current_tabpage()
  end
  return true
end

--- Check whether the response panel is open and showing the response buffer (not a load report).
---@param current_tab_only? boolean
---@return boolean
function M.is_showing_response(current_tab_only)
  if not M.is_window_open(current_tab_only) then
    return false
  end
  if M.state.panel_mode ~= "response" then
    return false
  end
  local buf = M.state.bufnr
  if not buf or not vim.api.nvim_buf_is_valid(buf) then
    return false
  end
  return vim.api.nvim_win_get_buf(M.state.winid) == buf
end

--- Track an explicit request execution start.
--- Starting a new request clears any prior dismissal from an earlier run.
function M.on_request_started()
  M.state.in_flight = M.state.in_flight + 1
  M.state.dismissed_while_running = false
end

--- Track an execution finishing (success or failure).
function M.on_request_finished()
  M.state.in_flight = math.max(0, M.state.in_flight - 1)
end

--- Mark that the user explicitly closed the response panel.
function M.on_user_closed()
  if M.state.in_flight > 0 then
    M.state.dismissed_while_running = true
  end
end

--- Mark that the user explicitly requested the response panel to open.
function M.on_user_opened()
  M.state.dismissed_while_running = false
end

return M
