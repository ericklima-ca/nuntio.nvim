if vim.g.loaded_nuntio then
  return
end
vim.g.loaded_nuntio = true

require("nuntio.ui.highlights").setup()
require("nuntio.ui.dividers").setup()
require("nuntio.lsp").setup()

local subcommands = {
  run = function() require("nuntio").run() end,
  run_all = function() require("nuntio").run_all() end,
  replay = function() require("nuntio").replay() end,
  open = function() require("nuntio").open() end,
  close = function() require("nuntio").close() end,
  toggle = function() require("nuntio").toggle() end,
  focus = function() require("nuntio").focus() end,
  response = function() require("nuntio").response() end,
  last = function() require("nuntio").last() end,
  view = function(name) require("nuntio").view(name) end,
  history = function(scope) require("nuntio").history(scope) end,
  diff = function() require("nuntio").diff() end,
  filter = function() require("nuntio").filter() end,
  filter_clear = function() require("nuntio").filter_clear() end,
  explore = function() require("nuntio").explore() end,
  json_tree = function() require("nuntio").json_tree() end,
  json_path = function() require("nuntio").json_path() end,
  generate_tests = function() require("nuntio").generate_tests() end,
  endpoints = function(src) require("nuntio").endpoints(src) end,
  openapi = function(...) require("nuntio").openapi(...) end,
  grpc = function(...) require("nuntio").grpc(...) end,
  help = function(ctx) require("nuntio").help(ctx) end,
  inspect = function() require("nuntio").inspect() end,
  curl = function() require("nuntio").copy_as_curl() end,
  from_curl = function() require("nuntio").from_curl() end,
  env = function() require("nuntio").select_env() end,
  find = function(scope) require("nuntio").find_request(scope) end,
  next = function() require("nuntio").jump_next() end,
  prev = function() require("nuntio").jump_prev() end,
  scratchpad = function() require("nuntio").scratchpad() end,
  cookies = function() require("nuntio").cookies() end,
  format = function() require("nuntio").format() end,
  clear_history = function() require("nuntio").clear_history() end,
  lsp_restart = function() require("nuntio.lsp").restart() end,
  load = function(...) require("nuntio").load(...) end,
  cancel = function() require("nuntio").cancel() end,
  -- Deprecated compatibility alias
  toggle_view = function() require("nuntio").toggle_view() end,
}

local deprecated_subcommands = {
  toggle_view = true,
}

--- Filter and sort completion candidates matching arglead
---@param candidates string[]
---@param arglead string
---@return string[]
local function filter_completions(candidates, arglead)
  local prefix = (arglead or ""):lower()
  local matched = {}
  for _, c in ipairs(candidates) do
    if prefix == "" or c:lower():sub(1, #prefix) == prefix then
      table.insert(matched, c)
    end
  end
  table.sort(matched)
  return matched
end

vim.api.nvim_create_user_command("Nuntio", function(opts)
  local arg = opts.fargs[1] or "run"
  local cmd = subcommands[arg]
  if cmd then
    local rest_args = {}
    for i = 2, #opts.fargs do
      table.insert(rest_args, opts.fargs[i])
    end
    if arg == "run" and opts.range > 0 then
      require("nuntio").run({ opts.line1, opts.line2 })
    else
      cmd(unpack(rest_args))
    end
  else
    vim.notify("Nuntio: unknown subcommand '" .. arg .. "'. Run :Nuntio help for available commands.", vim.log.levels.ERROR)
  end
end, {
  nargs = "*",
  range = true,
  complete = function(arglead, line)
    local words = vim.split(vim.trim(line), "%s+")
    local trailing_space = line:match("%s$") ~= nil

    if #words <= 1 or (#words == 2 and not trailing_space) then
      local names = {}
      for name in pairs(subcommands) do
        if not deprecated_subcommands[name] or (arglead and arglead:match("^toggle_")) then
          table.insert(names, name)
        end
      end
      return filter_completions(names, arglead)
    end

    local sub = words[2]
    if sub == "view" then
      local avail = require("nuntio.ui.view").get_view_completion_names()
      return filter_completions(avail, arglead)
    elseif sub == "find" then
      return filter_completions({ "buffer", "workspace" }, arglead)
    elseif sub == "history" then
      return filter_completions({ "all", "request" }, arglead)
    elseif sub == "help" then
      return filter_completions({ "response", "http", "load" }, arglead)
    elseif sub == "openapi" then
      return filter_completions({ "status", "reload", "clear", "auth", "trust" }, arglead)
    elseif sub == "grpc" then
      return filter_completions({ "introspect", "trust", "clear", "status" }, arglead)
    elseif sub == "load" then
      return filter_completions({ "requests=", "iterations=", "concurrency=", "duration=", "timeout=" }, arglead)
    end
    return {}
  end,
  desc = "Nuntio HTTP Client",
})

vim.api.nvim_create_user_command("NuntioFormat", function(opts)
  local bufnr = opts.buf or vim.api.nvim_get_current_buf()
  require("nuntio").format(bufnr)
end, {
  desc = "Format .http document with Nuntio LSP formatter",
})
