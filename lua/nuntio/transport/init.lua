local Config = require("nuntio.config")
local Grpc = require("nuntio.grpc")

local M = {}

M.GRPC_REQUIRES_NATIVE_ERR = 'gRPC requires transport = "native" and the nuntio binary.'

---@return "curl"|"native"
function M.get_name()
  local name = Config.get().transport
  if name == "native" then
    return "native"
  end
  return "curl"
end

---@param name? "curl"|"native"
---@return table
function M.get_backend(name)
  local active = name or M.get_name()
  if active == "native" then
    return require("nuntio.transport.native")
  end
  return require("nuntio.transport.curl")
end

--- Execute a resolved request using the configured transport backend.
--- A started request stays with its backend (never falls back across backends).
---@param request NuntioResolvedRequest
---@param on_complete fun(res: NuntioRawResponse|nil, err: string|nil)
---@param on_stream? fun(res: NuntioRawResponse)
---@return integer job_id
function M.execute(request, on_complete, on_stream)
  if Grpc.is_grpc(request) and M.get_name() ~= "native" then
    vim.schedule(function()
      on_complete(nil, M.GRPC_REQUIRES_NATIVE_ERR)
    end)
    return 0
  end
  local backend = M.get_backend()
  return backend.execute(request, on_complete, on_stream)
end

--- Cancel all in-flight jobs across both curl and native transports.
function M.cancel_all()
  require("nuntio.transport.curl").cancel_all()
  require("nuntio.transport.native").cancel_all()
end

return M
