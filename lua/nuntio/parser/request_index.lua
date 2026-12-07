local M = {}

local function add_candidate(index, name, candidate)
  if not name or name == "" then return end
  local list = index.names[name]
  if not list then
    list = {}
    index.names[name] = list
  end
  for _, existing in ipairs(list) do
    if existing.block == candidate.block then
      return
    end
  end
  table.insert(list, candidate)
end

--- Build a document-scoped index of request names and heading aliases.
---@param blocks NuntioBlock[]
---@param source_context? string|table
---@return table
function M.build(blocks, source_context)
  local source_key = type(source_context) == "string" and source_context
    or (type(source_context) == "table" and source_context.source_key)
  local index = { source_key = source_key, names = {}, declarations = {}, blocks = blocks or {} }

  for _, block in ipairs(blocks or {}) do
    if not block.is_shared and block.url and block.url ~= "" then
      local candidate = {
        name = block.explicit_name or block.heading or block.name,
        explicit = block.explicit_name ~= nil and block.explicit_name ~= "",
        line = block.explicit_name_line or block.start_line or 1,
        col = block.explicit_name_col or 0,
        heading = block.heading,
        block = block,
      }

      if candidate.explicit then
        local declarations = index.declarations[block.explicit_name]
        if not declarations then
          declarations = {}
          index.declarations[block.explicit_name] = declarations
        end
        table.insert(declarations, candidate)
        add_candidate(index, block.explicit_name, candidate)
      end

      if block.heading and block.heading ~= "" then
        add_candidate(index, block.heading, {
          name = block.heading,
          explicit = false,
          line = block.heading_line or block.start_line or 1,
          col = block.heading_col or 0,
          heading = block.heading,
          block = block,
        })
      elseif not candidate.explicit and block.name and block.name ~= "" then
        add_candidate(index, block.name, candidate)
      end
    end
  end

  return index
end

--- Resolve a name without selecting an arbitrary declaration.
---@param index table
---@param name string
---@return { status: "resolved"|"undefined"|"ambiguous", declaration?: table, candidates: table[] }
function M.resolve(index, name)
  local candidates = index and index.names and index.names[name] or nil
  if not candidates or #candidates == 0 then
    return { status = "undefined", candidates = {} }
  end
  if #candidates > 1 then
    return { status = "ambiguous", candidates = candidates }
  end
  return { status = "resolved", declaration = candidates[1], candidates = candidates }
end

---@param index table
---@param name string
---@return table[]
function M.get_candidates(index, name)
  local resolved = M.resolve(index, name)
  return resolved.candidates
end

--- Return only duplicate explicit declarations (duplicate headings remain legal).
---@param index table
---@return table[]
function M.get_duplicates(index)
  local duplicates = {}
  for name, declarations in pairs(index and index.declarations or {}) do
    if #declarations > 1 then
      table.insert(duplicates, { name = name, declarations = declarations })
    end
  end
  table.sort(duplicates, function(a, b) return a.name < b.name end)
  return duplicates
end

return M
