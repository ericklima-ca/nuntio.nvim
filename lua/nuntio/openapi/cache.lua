local Auth = require("nuntio.openapi.auth")

local M = {}

---@class NuntioOpenApiInFlight
---@field gen integer
---@field req_id integer
---@field handle? NuntioOpenApiFetchHandle
---@field callbacks (fun(spec: NuntioOpenApiSpec|nil, err: NuntioOpenApiFetchError|nil))[]

local state = {
  generation = 1,
  next_req_id = 0,
  manual_seq = 0,
  manual_spec = nil,
  manual_source = nil,
  file_cache = {},
  url_cache = {},
  url_errors = {},
  in_flight = {},
  trusted_urls = {},
}

--- Normalize a URL for cache/dedup keys (falls back to raw trimmed string).
---@param url string
---@return string
function M.url_key(url)
  local parsed = Auth.parse_url(url)
  if parsed then
    return parsed.normalized
  end
  return tostring(url or "")
end

--- Return current global cache generation.
---@return integer
function M.generation()
  return state.generation
end

-- Local file cache ----------------------------------------------------------

---@param abs_path string
---@param mtime number
---@param size number
---@return NuntioOpenApiSpec|nil
function M.get_file(abs_path, mtime, size)
  local cached = state.file_cache[abs_path]
  if cached and cached.mtime == mtime and cached.size == size then
    return cached.spec
  end
  return nil
end

---@param abs_path string
---@param mtime number
---@param size number
---@param spec NuntioOpenApiSpec
function M.set_file(abs_path, mtime, size, spec)
  state.file_cache[abs_path] = { mtime = mtime, size = size, spec = spec }
end

function M.clear_files()
  state.file_cache = {}
end

-- Remote URL success & error caches -----------------------------------------

---@param url string
---@return NuntioOpenApiSpec|nil
function M.get_url_spec(url)
  return state.url_cache[M.url_key(url)]
end

---@param url string
---@param spec NuntioOpenApiSpec
function M.set_url_spec(url, spec)
  local key = M.url_key(url)
  state.url_cache[key] = spec
  state.url_errors[key] = nil
end

---@param url string
---@return NuntioOpenApiFetchError|nil
function M.get_url_error(url)
  return state.url_errors[M.url_key(url)]
end

---@param url string
---@param err NuntioOpenApiFetchError
function M.set_url_error(url, err)
  local key = M.url_key(url)
  state.url_errors[key] = err
  state.url_cache[key] = nil
end

-- In-flight request deduplication & multi-callback queue --------------------

---@param url string
---@return boolean
function M.is_in_flight(url)
  return state.in_flight[M.url_key(url)] ~= nil
end

--- Attach a callback to an already in-flight request for `url`.
--- Returns `true` if joined (caller should NOT start another fetch), `false` otherwise.
---@param url string
---@param cb? fun(spec: NuntioOpenApiSpec|nil, err: NuntioOpenApiFetchError|nil)
---@return boolean
function M.join_in_flight(url, cb)
  local entry = state.in_flight[M.url_key(url)]
  if not entry then
    return false
  end
  if type(cb) == "function" then
    table.insert(entry.callbacks, cb)
  end
  return true
end

--- Register a new in-flight request for `url` with an initial optional callback.
---@param url string
---@param cb? fun(spec: NuntioOpenApiSpec|nil, err: NuntioOpenApiFetchError|nil)
---@return { key: string, gen: integer, req_id: integer }
function M.start_in_flight(url, cb)
  local key = M.url_key(url)
  -- Cancel any lingering entry for this key before replacing
  local prev = state.in_flight[key]
  if prev and prev.handle then
    pcall(function() prev.handle:cancel() end)
  end

  state.next_req_id = state.next_req_id + 1
  local req_id = state.next_req_id
  local gen = state.generation
  local callbacks = {}
  if type(cb) == "function" then
    table.insert(callbacks, cb)
  end

  state.in_flight[key] = {
    gen = gen,
    req_id = req_id,
    handle = nil,
    callbacks = callbacks,
  }
  return { key = key, gen = gen, req_id = req_id }
end

--- Associate a cancellable fetch handle with an active in-flight entry.
--- If the entry was already invalidated/superseded, immediately cancels the handle.
---@param key string
---@param req_id integer
---@param handle NuntioOpenApiFetchHandle
function M.attach_handle(key, req_id, handle)
  local entry = state.in_flight[key]
  if not entry or entry.req_id ~= req_id then
    if handle then
      pcall(function() handle:cancel() end)
    end
    return
  end
  entry.handle = handle
end

--- Complete an in-flight request if and only if its generation and request ID are still current.
--- Updates success/error caches and invokes ALL queued callbacks.
---@param key string
---@param gen integer
---@param req_id integer
---@param spec NuntioOpenApiSpec|nil
---@param err NuntioOpenApiFetchError|nil
---@return boolean committed False if the request was stale or cancelled
function M.finish_in_flight(key, gen, req_id, spec, err)
  if gen ~= state.generation then
    return false
  end
  local entry = state.in_flight[key]
  if not entry or entry.req_id ~= req_id then
    return false
  end

  state.in_flight[key] = nil

  if spec then
    state.url_cache[key] = spec
    state.url_errors[key] = nil
  elseif err then
    state.url_errors[key] = err
    state.url_cache[key] = nil
  end

  local callbacks = entry.callbacks
  for _, cb in ipairs(callbacks) do
    local ok, cb_err = pcall(cb, spec, err)
    if not ok then
      vim.schedule(function()
        vim.notify("Nuntio OpenAPI callback error: " .. tostring(cb_err), vim.log.levels.ERROR)
      end)
    end
  end

  return true
end

--- Cancel any in-flight request and clear cached success/error for a single URL.
---@param url string
function M.invalidate_url(url)
  local key = M.url_key(url)
  local entry = state.in_flight[key]
  if entry then
    state.in_flight[key] = nil
    if entry.handle then
      pcall(function() entry.handle:cancel() end)
    end
  end
  state.url_cache[key] = nil
  state.url_errors[key] = nil
end

--- Cancel all in-flight requests and clear all remote URL caches (preserves trust & manual source).
function M.invalidate_all_urls()
  state.generation = state.generation + 1
  for key, entry in pairs(state.in_flight) do
    state.in_flight[key] = nil
    if entry.handle then
      pcall(function() entry.handle:cancel() end)
    end
  end
  state.url_cache = {}
  state.url_errors = {}
end

-- Race-free manual spec selection -------------------------------------------

--- Begin an asynchronous manual spec selection, returning sequence and generation tokens.
---@param source string
---@return integer seq, integer gen
function M.begin_manual(source)
  state.manual_seq = state.manual_seq + 1
  state.manual_source = source
  return state.manual_seq, state.generation
end

--- Commit an asynchronous manual spec result only if no newer manual selection or clear occurred.
---@param seq integer
---@param gen integer
---@param source string
---@param spec NuntioOpenApiSpec
---@return boolean committed
function M.commit_manual(seq, gen, source, spec)
  if seq ~= state.manual_seq or gen ~= state.generation then
    return false
  end
  state.manual_source = source
  state.manual_spec = spec
  return true
end

--- Commit a synchronous manual spec selection (supersedes any older in-flight async manual loads).
---@param source string
---@param spec NuntioOpenApiSpec
function M.set_manual_sync(source, spec)
  state.manual_seq = state.manual_seq + 1
  state.manual_source = source
  state.manual_spec = spec
end

---@return NuntioOpenApiSpec|nil spec, string|nil source
function M.get_manual()
  return state.manual_spec, state.manual_source
end

--- Clear only the resolved manual spec (keeping manual_source when reloading).
function M.clear_manual_spec()
  state.manual_spec = nil
end

-- Session trust management --------------------------------------------------

---@param url string
function M.trust_url(url)
  local key = M.url_key(url)
  if key ~= "" then
    state.trusted_urls[key] = true
  end
end

---@param url string
---@return boolean
function M.is_session_trusted(url)
  return state.trusted_urls[M.url_key(url)] == true
end

-- Full reset ----------------------------------------------------------------

--- Cancel all active fetches, bump generation & manual sequence, and clear all caches/trust/manual state.
function M.clear()
  state.generation = state.generation + 1
  state.manual_seq = state.manual_seq + 1
  for key, entry in pairs(state.in_flight) do
    state.in_flight[key] = nil
    if entry.handle then
      pcall(function() entry.handle:cancel() end)
    end
  end
  state.file_cache = {}
  state.url_cache = {}
  state.url_errors = {}
  state.trusted_urls = {}
  state.manual_spec = nil
  state.manual_source = nil
end

return M
