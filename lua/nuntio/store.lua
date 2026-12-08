local RequestId = require("nuntio.request_id")
local Utils = require("nuntio.utils")

local M = {}

---@class NuntioStoredResponse
---@field id string Unique ID
---@field name? string Request name if named
---@field method string HTTP method
---@field url string Final requested URL
---@field status number HTTP status code
---@field status_text? string Status text (e.g. OK)
---@field http_version? string Captured HTTP protocol version (e.g. "HTTP/1.1", "HTTP/2", "HTTP/3")
---@field headers table<string, string> Case-insensitive headers table
---@field raw_headers string Raw headers string
---@field cookies table<string, table> Parsed cookies
---@field body string Response body text
---@field raw_body string Raw body
---@field json? any Decoded JSON if body is valid JSON
---@field time number Total time in ms
---@field stats? table Timing statistics
---@field verbose? string Curl verbose output
---@field stream? NuntioEventStream Status and received byte count for an SSE response
---@field timestamp number Unix timestamp
---@field env? string Active environment at execution time
---@field assertions? NuntioAssertionSummary Results of `# @assert` checks
---@field chain? table Chain execution metadata
---@field exported_vars? table Dynamic session exports
---@field request_ref? NuntioRequestRef Originating request identity metadata
---@field request_snapshot? { method: string, url: string, headers: table<string, string>, body: string } Sent request snapshot

--- Monotonic counter guaranteeing unique response IDs within a session
local id_seq = 0

--- In-memory store
---@type NuntioStoredResponse[]
M.history = {}

--- Deprecated empty maps retained for callers that inspect the former API.
--- They are intentionally never populated: names are document-scoped.
---@type table<string, NuntioStoredResponse>
M.by_name = {}

--- Deprecated empty map retained for compatibility; see `get_request_by_name`.
---@type table<string, table>
M.sent_requests = {}

--- Script global variables
---@type table<string, any>
M.globals = {}

--- Values entered via # @secret: kept in memory only, never written to disk
---@type table<string, string>
M.secrets = {}

--- Map of variable name -> producer info { req_name?: string, path?: string, type?: string }
---@type table<string, table>
M.var_producers = {}

--- Selected environment by buffer number or "__global__"
---@type table<string|number, string>
M.selected_env = {}

--- Last executed request context for replay
---@type table|nil
M.last_request = nil

--- Generate a unique response ID
---@return string
function M.next_id()
  id_seq = id_seq + 1
  return string.format("resp_%d_%d", os.time(), id_seq)
end

local function get_globals_file()
  local data_dir = vim.fn.stdpath("data")
  return vim.fs.joinpath(data_dir, "nuntio_globals.json")
end

--- Load persisted globals from disk
function M.load_globals()
  local file = get_globals_file()
  local content = Utils.read_file(file)
  if content then
    local data = Utils.json_decode(content)
    if type(data) == "table" then
      M.globals = data
    end
  end
end

--- Save globals to disk
function M.save_globals()
  local file = get_globals_file()
  Utils.write_file(file, Utils.json_encode(M.globals, true))
end

--- Record a response in history. Current semantic lookups use request identity.
---@param response NuntioStoredResponse
---@param request_details? table
function M.add_response(response, request_details)
  if not response.id or response.id == "" then
    response.id = M.next_id()
  end

  if request_details and not response.request_snapshot then
    response.request_snapshot = {
      method = request_details.method or response.method,
      url = request_details.url or response.url,
      headers = vim.deepcopy(request_details.headers or {}),
      body = request_details.body or "",
    }
  end

  table.insert(M.history, response)
  -- Cap history at 50
  if #M.history > 50 then
    local removed = table.remove(M.history, 1)
    local completion = package.loaded["nuntio.parser.json_completion"]
    if completion and completion.invalidate and removed.id then completion.invalidate(removed.id) end
  end

end

--- Get last executed response
---@return NuntioStoredResponse|nil
function M.get_last_response()
  return M.history[#M.history]
end

--- Look up a stored response by its unique ID
---@param id? string
---@return NuntioStoredResponse|nil resp, integer|nil idx
function M.get_by_id(id)
  if not id then return nil, nil end
  for i = #M.history, 1, -1 do
    if M.history[i].id == id then
      return M.history[i], i
    end
  end
  return nil, nil
end

--- Find the 1-based history index for a response object or ID
---@param resp_or_id? NuntioStoredResponse|string
---@return integer|nil
function M.index_of(resp_or_id)
  if not resp_or_id then return nil end
  local target_id = type(resp_or_id) == "table" and resp_or_id.id or resp_or_id
  for i = #M.history, 1, -1 do
    if (type(resp_or_id) == "table" and M.history[i] == resp_or_id)
      or (target_id and M.history[i].id == target_id)
    then
      return i
    end
  end
  return nil
end

--- Find the latest response associated with a specific request ref (never executes HTTP)
---@param req_ref NuntioRequestRef
---@param all_blocks? NuntioBlock[]
---@return NuntioStoredResponse|nil resp
---@return { status: "matched"|"none"|"ambiguous", tier?: string, candidates?: NuntioStoredResponse[], reason?: string } meta
function M.find_response_for_request(req_ref, all_blocks)
  return RequestId.match_history(req_ref, M.history, all_blocks)
end

--- Find the latest response for an exact logical declaration, without historical
--- name/fingerprint/position heuristics.
---@param req_ref NuntioRequestRef
---@return NuntioStoredResponse|nil resp
---@return table meta
function M.find_semantic_response(req_ref)
  return RequestId.match_semantic_history(req_ref, M.history)
end

--- List historical responses associated with a specific request ref (newest first)
---@param req_ref NuntioRequestRef
---@return NuntioStoredResponse[]
function M.get_history_for_request(req_ref)
  return RequestId.filter_history(req_ref, M.history)
end

--- Resolve a response by name within a supplied document semantic context.
--- Calls without a context deliberately return nil rather than using a global alias.
---@param name string
---@param request_ctx? NuntioRequestContext
---@return NuntioStoredResponse|nil
function M.get_by_name(name, request_ctx)
  if not request_ctx or not request_ctx.index or not request_ctx.bufnr then return nil end
  local RequestIndex = require("nuntio.parser.request_index")
  local resolution = RequestIndex.resolve(request_ctx.index, name)
  if resolution.status ~= "resolved" then return nil end
  local RequestId = require("nuntio.request_id")
  local ref = RequestId.from_block(resolution.declaration.block, request_ctx.bufnr, request_ctx.all_blocks, nil, request_ctx.source)
  return M.find_semantic_response(ref)
end

--- Get sent request details by a uniquely resolved name in one document.
---@param name string
---@param request_ctx? NuntioRequestContext
---@return table|nil
function M.get_request_by_name(name, request_ctx)
  local response = M.get_by_name(name, request_ctx)
  return response and response.request_snapshot or nil
end

--- Clear response history
function M.clear_history()
  M.history = {}
  M.by_name = {}
  M.sent_requests = {}
  local completion = package.loaded["nuntio.parser.json_completion"]
  if completion and completion.invalidate then completion.invalidate() end
  local session = package.loaded["nuntio.ui.session"]
  if session and session.reset then
    session.reset()
  end
end

--- Global variable getter
---@param key string
---@return any
function M.get_global(key)
  local secret = M.secrets[key]
  if secret ~= nil then
    return secret
  end
  return M.globals[key]
end

--- Global variable setter
---@param key string
---@param value any
---@param producer_info? table
function M.set_global(key, value, producer_info)
  -- A persisted value replaces any in-memory secret of the same name
  M.secrets[key] = nil
  M.globals[key] = value
  if producer_info then
    M.var_producers[key] = producer_info
  end
  M.save_globals()
end

--- Get producer info for a variable
---@param key string
---@return table|nil
function M.get_var_producer(key)
  return M.var_producers[key]
end

--- Clear a specific global variable
---@param key string
function M.clear_global(key)
  M.secrets[key] = nil
  M.globals[key] = nil
  M.save_globals()
end

--- Clear all global variables
function M.clear_all_globals()
  M.secrets = {}
  M.globals = {}
  M.save_globals()
end

--- Store a secret for this session only (never persisted)
---@param key string
---@param value string
function M.set_secret(key, value)
  M.secrets[key] = value
  -- Scrub a copy persisted by earlier versions, or by a # @prompt of the same name
  if M.globals[key] ~= nil then
    M.globals[key] = nil
    M.var_producers[key] = nil
    M.save_globals()
  end
end

-- Initialize globals on module load
M.load_globals()

return M
