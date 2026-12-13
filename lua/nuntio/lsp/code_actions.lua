local Document = require("nuntio.parser.document")
local Grpc = require("nuntio.grpc")
local HeaderChecks = require("nuntio.lsp.header_checks")
local RequestIndex = require("nuntio.parser.request_index")

local M = {}

--- Get available code actions for buffer position
---@param bufnr integer
---@param lnum integer 0-based
---@return table[]
function M.get_code_actions(bufnr, lnum)
  local lines = vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
  local blocks = Document.parse_document(lines)
  local block = Document.get_block_at_line(blocks, lnum + 1)

  local actions = {}

  local explicit_name = block and block.explicit_name
  if explicit_name then
    local request_index = RequestIndex.build(blocks)
    for _, duplicate in ipairs(RequestIndex.get_duplicates(request_index)) do
      if duplicate.name == explicit_name then
        local used = {}
        for name in pairs(request_index.names) do used[name] = true end
        local suffix = 2
        while used[explicit_name .. "_" .. suffix] do suffix = suffix + 1 end
        local name_line = (block.explicit_name_line or block.start_line) - 1
        local name_col = block.explicit_name_col or 0
        local uri = vim.uri_from_bufnr(bufnr)
        table.insert(actions, {
          title = string.format("Nuntio: Rename duplicate '%s' to '%s_%d'", explicit_name, explicit_name, suffix),
          kind = "quickfix",
          edit = {
            changes = {
              [uri] = {
                {
                  range = {
                    start = { line = name_line, character = name_col },
                    ["end"] = { line = name_line, character = name_col + #explicit_name },
                  },
                  newText = explicit_name .. "_" .. suffix,
                },
              },
            },
          },
        })
        break
      end
    end
  end

  if block and HeaderChecks.missing_json_content_type(block, blocks) then
    local insert_at = HeaderChecks.header_insert_line(block, lines)
    table.insert(actions, {
      title = "Nuntio: Add Content-Type: application/json",
      kind = "quickfix",
      isPreferred = true,
      edit = {
        changes = {
          [vim.uri_from_bufnr(bufnr)] = {
            {
              range = {
                start = { line = insert_at, character = 0 },
                ["end"] = { line = insert_at, character = 0 },
              },
              newText = "Content-Type: application/json\n",
            },
          },
        },
      },
    })
  end

  if block then
    for _, issue in ipairs(HeaderChecks.duplicate_singletons(block)) do
      local l = issue.header.line - 1
      if l == lnum then
        table.insert(actions, {
          title = string.format("Nuntio: Remove duplicate '%s' header", issue.header.name),
          kind = "quickfix",
          edit = {
            changes = {
              [vim.uri_from_bufnr(bufnr)] = {
                {
                  range = {
                    start = { line = l, character = 0 },
                    ["end"] = { line = l + 1, character = 0 },
                  },
                  newText = "",
                },
              },
            },
          },
        })
      end
    end
  end

  if block and not block.is_shared then
    local target_name = block.name or (block.metadata and block.metadata.name) or block.method .. " " .. block.url
    table.insert(actions, {
      title = "Nuntio: Run " .. target_name,
      kind = "quickfix",
      command = {
        title = "Run Request",
        command = "nuntio.run",
      },
    })
    if not Grpc.is_grpc(block) then
      table.insert(actions, {
        title = "Nuntio: Copy as cURL",
        kind = "refactor",
        command = {
          title = "Copy cURL",
          command = "nuntio.copy_curl",
        },
      })
    end
    table.insert(actions, {
      title = "Nuntio: View request response",
      kind = "quickfix",
      command = {
        title = "View Request Response",
        command = "nuntio.response",
      },
    })
    table.insert(actions, {
      title = "Nuntio: Inspect resolved request",
      kind = "refactor",
      command = {
        title = "Inspect Request",
        command = "nuntio.inspect",
      },
    })
  end

  table.insert(actions, {
    title = "Nuntio: Run all requests",
    kind = "source",
    command = {
      title = "Run All",
      command = "nuntio.run_all",
    },
  })
  table.insert(actions, {
    title = "Nuntio: Switch environment",
    kind = "source",
    command = {
      title = "Select Environment",
      command = "nuntio.select_env",
    },
  })
  table.insert(actions, {
    title = "Nuntio: Open cookie jar",
    kind = "source",
    command = {
      title = "Open Cookies",
      command = "nuntio.cookies",
    },
  })
  table.insert(actions, {
    title = "Nuntio: Response history",
    kind = "source",
    command = {
      title = "Response History",
      command = "nuntio.history",
    },
  })

  return actions
end

--- Return all declarations matching a request reference under the cursor.
---@param bufnr integer
---@param lnum integer 0-based
---@param col integer 0-based byte column
---@return table[]
function M.get_definitions(bufnr, lnum, col)
  local lines = vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
  local line = lines[lnum + 1] or ""
  local name, name_col
  for _, pattern in ipairs({
    "{{%s*()([%w_%-]+)%.response%.",
    "{{%s*()([%w_%-]+)%.request%.",
  }) do
    for start, candidate in line:gmatch(pattern) do
      local start_col = start - 1
      if col >= start_col and col <= start_col + #candidate then
        name, name_col = candidate, start_col
        break
      end
    end
    if name then break end
  end
  if not name then return {} end

  local blocks = Document.parse_document(lines)
  local index = RequestIndex.build(blocks)
  local candidates = RequestIndex.get_candidates(index, name)
  local uri = vim.uri_from_bufnr(bufnr)
  local locations = {}
  for _, candidate in ipairs(candidates) do
    local start_col = candidate.col or 0
    locations[#locations + 1] = {
      uri = uri,
      range = {
        start = { line = candidate.line - 1, character = start_col },
        ["end"] = { line = candidate.line - 1, character = start_col + #name },
      },
    }
  end
  return locations
end

--- Execute a code action command
---@param cmd string
function M.execute_command(cmd)
  if cmd == "nuntio.run" then
    require("nuntio").run()
  elseif cmd == "nuntio.run_all" then
    require("nuntio").run_all()
  elseif cmd == "nuntio.copy_curl" then
    require("nuntio").copy_as_curl()
  elseif cmd == "nuntio.inspect" then
    require("nuntio").inspect()
  elseif cmd == "nuntio.response" then
    require("nuntio").response()
  elseif cmd == "nuntio.select_env" then
    require("nuntio").select_env()
  elseif cmd == "nuntio.cookies" then
    require("nuntio").cookies()
  elseif cmd == "nuntio.history" then
    require("nuntio.ui.history").open()
  end
end

return M
