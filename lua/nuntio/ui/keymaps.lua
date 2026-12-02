local Config = require("nuntio.config")

local M = {}

---@class NuntioKeymapDef
---@field id string Config field under `ui.keymaps`
---@field group "Navigation"|"Actions"|"Window"
---@field desc string Short human description (also used for which-key)
---@field fn fun() Action callback

--- Canonical response-buffer keymap definitions.
--- Single source of truth used for both buffer-local registration and `?` contextual help.
---@return NuntioKeymapDef[]
function M.response_definitions()
  return {
    -- Navigation
    {
      id = "next_view",
      group = "Navigation",
      desc = "Next response view",
      fn = function() require("nuntio.ui.view").next_view() end,
    },
    {
      id = "prev_view",
      group = "Navigation",
      desc = "Previous response view",
      fn = function() require("nuntio.ui.view").prev_view() end,
    },
    {
      id = "select_view",
      group = "Navigation",
      desc = "Select response view",
      fn = function() require("nuntio.ui.view").select_view_interactive() end,
    },
    {
      id = "prev_history",
      group = "Navigation",
      desc = "Previous historical response",
      fn = function() require("nuntio.ui.view").nav_history(-1) end,
    },
    {
      id = "next_history",
      group = "Navigation",
      desc = "Next historical response",
      fn = function() require("nuntio.ui.view").nav_history(1) end,
    },

    -- Actions
    {
      id = "filter",
      group = "Actions",
      desc = "Filter response",
      fn = function() require("nuntio.ui.filter").open() end,
    },
    {
      id = "filter_clear",
      group = "Actions",
      desc = "Clear response filter",
      fn = function() require("nuntio.ui.filter").clear() end,
    },
    {
      id = "copy_body",
      group = "Actions",
      desc = "Copy response body",
      fn = function() require("nuntio.ui.view").copy_body() end,
    },
    {
      id = "copy_headers",
      group = "Actions",
      desc = "Copy response headers",
      fn = function() require("nuntio.ui.view").copy_headers() end,
    },
    {
      id = "copy_curl",
      group = "Actions",
      desc = "Copy request as cURL",
      fn = function() require("nuntio.ui.view").copy_as_curl() end,
    },
    {
      id = "json_explore",
      group = "Actions",
      desc = "JSON Explorer / actions at cursor",
      fn = function() require("nuntio.ui.json_explorer").open_actions() end,
    },
    {
      id = "copy_jsonpath",
      group = "Actions",
      desc = "Copy JSONPath at cursor",
      fn = function() require("nuntio.ui.json_explorer").copy_path_at_cursor() end,
    },
    {
      id = "generate_tests",
      group = "Actions",
      desc = "Generate # @assert tests",
      fn = function() require("nuntio.ui.test_gen_view").open() end,
    },
    {
      id = "history",
      group = "Actions",
      desc = "Open response history",
      fn = function() require("nuntio.ui.history").open() end,
    },
    {
      id = "diff",
      group = "Actions",
      desc = "Compare with previous response",
      fn = function() require("nuntio.ui.history").diff_previous() end,
    },
    {
      id = "replay",
      group = "Actions",
      desc = "Replay latest request",
      fn = function() require("nuntio").replay() end,
    },

    -- Window
    {
      id = "help",
      group = "Window",
      desc = "Show contextual help",
      fn = function() require("nuntio.ui.help").open("response") end,
    },
    {
      id = "close",
      group = "Window",
      desc = "Close response window",
      fn = function() require("nuntio.ui.view").close() end,
    },
  }
end

--- Resolve currently enabled response mappings from Config.
---@return { id: string, group: string, key: string, desc: string, fn: fun() }[]
function M.get_active_response_keymaps()
  local cfg = Config.get()
  local km_cfg = (cfg.ui and cfg.ui.keymaps) or {}
  if km_cfg.enabled == false then
    return {}
  end

  local active = {}
  for _, def in ipairs(M.response_definitions()) do
    local key = km_cfg[def.id]
    if type(key) == "string" and key ~= "" then
      table.insert(active, {
        id = def.id,
        group = def.group,
        key = key,
        desc = def.desc,
        fn = def.fn,
      })
    end
  end
  return active
end

--- Look up the configured key string for a response action id (or nil if disabled).
---@param id string
---@return string|nil
function M.get_key(id)
  local cfg = Config.get()
  local km_cfg = (cfg.ui and cfg.ui.keymaps) or {}
  if km_cfg.enabled == false then
    return nil
  end
  local key = km_cfg[id]
  if type(key) == "string" and key ~= "" then
    return key
  end
  return nil
end

--- Track keys registered by Nuntio on a given buffer so re-applying config cleans up stale ones.
---@type table<integer, string[]>
local registered_by_buf = {}

--- Register all enabled response buffer-local keymaps from the single registry.
--- Preserves native Vim navigation (h/j/k/l, w/b/e, {/}, v/V, y, /, n/N, f/F/t/T, z*, gx, etc.).
---@param bufnr integer
function M.apply_response_keymaps(bufnr)
  if not bufnr or not vim.api.nvim_buf_is_valid(bufnr) then
    return
  end

  -- Clear any previously registered Nuntio mappings on this buffer
  if registered_by_buf[bufnr] then
    for _, old_lhs in ipairs(registered_by_buf[bufnr]) do
      pcall(vim.keymap.del, "n", old_lhs, { buffer = bufnr })
    end
  end

  local applied = {}
  local active = M.get_active_response_keymaps()
  for _, entry in ipairs(active) do
    vim.keymap.set("n", entry.key, entry.fn, {
      buffer = bufnr,
      nowait = true,
      silent = true,
      desc = "Nuntio: " .. entry.desc,
    })
    table.insert(applied, entry.key)
  end

  registered_by_buf[bufnr] = applied
end

--- Load report buffer keymap definitions (single source of truth for load view & help).
---@return { group: string, key: string, desc: string, fn: fun() }[]
function M.load_definitions()
  local close_key = M.get_key("close") or "q"
  local help_key = M.get_key("help") or "?"
  return {
    {
      group = "Actions",
      key = "<C-c>",
      desc = "Cancel running load test",
      fn = function() require("nuntio").cancel() end,
    },
    {
      group = "Actions",
      key = "R",
      desc = "Rerun load test",
      fn = function() require("nuntio.ui.load_view").rerun() end,
    },
    {
      group = "Window",
      key = help_key,
      desc = "Show contextual help",
      fn = function() require("nuntio.ui.help").open("load") end,
    },
    {
      group = "Window",
      key = close_key,
      desc = "Close load report window",
      fn = function() require("nuntio.ui.view").close() end,
    },
  }
end

--- Register load report buffer-local keymaps.
---@param bufnr integer
function M.apply_load_keymaps(bufnr)
  if not bufnr or not vim.api.nvim_buf_is_valid(bufnr) then
    return
  end
  local cfg = Config.get()
  local km_cfg = (cfg.ui and cfg.ui.keymaps) or {}
  if km_cfg.enabled == false then
    return
  end
  for _, entry in ipairs(M.load_definitions()) do
    vim.keymap.set("n", entry.key, entry.fn, {
      buffer = bufnr,
      nowait = true,
      silent = true,
      desc = "Nuntio: " .. entry.desc,
    })
  end
end

--- Clean up tracking when a buffer is wiped
---@param bufnr integer
function M.on_buf_wipe(bufnr)
  registered_by_buf[bufnr] = nil
end

return M
