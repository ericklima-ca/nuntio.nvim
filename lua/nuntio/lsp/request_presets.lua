local M = {}

local catalog

function M.list()
  if not catalog then
    local path = vim.api.nvim_get_runtime_file("cli/presets/request_presets.json", false)[1]
    if not path then return {} end
    catalog = vim.json.decode(table.concat(vim.fn.readfile(path), "\n"))
  end
  return catalog
end

function M.match_body(block)
  if not block or block.protocol ~= "http" or block.method:upper() ~= "POST"
    or block.body ~= "" or block.body_file then
    return nil
  end

  local path = require("nuntio.openapi.spec").extract_url_path(block.url)
  if path:sub(1, 1) ~= "/" then return nil end
  for _, preset in ipairs(M.list()) do
    if path == preset.root_alias or path:sub(-#preset.path_suffix) == preset.path_suffix then
      return preset
    end
  end
end

function M.body_template(preset, first_stop)
  return (preset.body
    :gsub("{{openaiModel}}", "<<" .. first_stop .. ":{{openaiModel}}>>")
    :gsub("Write your prompt here%.", "<<" .. (first_stop + 1) .. ":Write your prompt here.>>"))
end

return M
