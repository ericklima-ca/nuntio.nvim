local Config = require("nuntio.config")
local EventStream = require("nuntio.transport.event_stream")
local Utils = require("nuntio.utils")

local M = {}

M.PROTOCOL_VERSION = 1

--- Active native transport jobs (for cancellation)
---@type table<integer, vim.SystemObj>
M.active_jobs = {}

local job_counter = 0
local cancelled_jobs = {}
local STREAM_UPDATE_INTERVAL = 40

local HTTP_STATUS_TEXT = {
  [100] = "Continue",
  [101] = "Switching Protocols",
  [200] = "OK",
  [201] = "Created",
  [202] = "Accepted",
  [204] = "No Content",
  [206] = "Partial Content",
  [301] = "Moved Permanently",
  [302] = "Found",
  [303] = "See Other",
  [304] = "Not Modified",
  [307] = "Temporary Redirect",
  [308] = "Permanent Redirect",
  [400] = "Bad Request",
  [401] = "Unauthorized",
  [403] = "Forbidden",
  [404] = "Not Found",
  [405] = "Method Not Allowed",
  [408] = "Request Timeout",
  [409] = "Conflict",
  [410] = "Gone",
  [413] = "Payload Too Large",
  [415] = "Unsupported Media Type",
  [422] = "Unprocessable Entity",
  [429] = "Too Many Requests",
  [500] = "Internal Server Error",
  [502] = "Bad Gateway",
  [503] = "Service Unavailable",
  [504] = "Gateway Timeout",
}

local function base64_encode(data)
  return vim.base64.encode(data)
end

local function base64_decode(data)
  local ok, decoded = pcall(vim.base64.decode, data)
  if ok then
    return decoded
  end
  return nil
end

local function format_curl_option(raw_flag)
  if #raw_flag == 1 then
    return "-" .. raw_flag
  end
  return "--" .. raw_flag
end

--- Validate whether a resolved request is compatible with the native transport.
--- Fails before spawning a process or opening any network connection.
---@param request NuntioResolvedRequest
---@return boolean ok
---@return string|nil err
function M.validate_request(request)
  local metadata = request.metadata or {}
  local keys = vim.tbl_keys(metadata)
  table.sort(keys)

  for _, k in ipairs(keys) do
    local raw_flag = k:match("^curl%-(.+)$")
    if raw_flag then
      local cli_opt = format_curl_option(raw_flag)
      return false, string.format(
        "Native transport does not support '# @%s' (curl option '%s'). Switch transport to 'curl' or remove the directive.",
        k,
        cli_opt
      )
    end
  end

  if metadata["cookie-jar"] and #metadata["cookie-jar"] > 0 then
    return false,
      "Native transport does not support '# @cookie-jar'. Switch transport to 'curl' or remove the directive."
  end

  if request.http_version and request.http_version ~= "" then
    local v = request.http_version
    if v ~= "HTTP/1.0" and v ~= "HTTP/1.1" and v ~= "HTTP/2" and v ~= "HTTP/2.0" then
      return false, string.format(
        "Native transport does not support '%s' (supported: HTTP/1.1, HTTP/2). Switch transport to 'curl'.",
        v
      )
    end
  end

  local ct_val = nil
  for k, v in pairs(request.headers or {}) do
    if k:lower() == "content-type" then
      ct_val = v
      break
    end
  end
  if ct_val and ct_val:lower():find("multipart/form-data", 1, true) then
    local trimmed_body = Utils.trim(request.body or "")
    local is_raw_multipart = trimmed_body:match("^%-%-") ~= nil
      or ct_val:lower():find("boundary=", 1, true) ~= nil
    if not is_raw_multipart and trimmed_body ~= "" then
      return false,
        "Native transport does not support simplified multipart/form-data. Use an explicit boundary or switch transport to 'curl'."
    end
  end

  return true, nil
end

--- Resolve configured path to the standalone `nuntio` binary.
---@return string
function M.resolve_binary()
  local cfg = Config.get()
  if cfg.native_path and cfg.native_path ~= "" then
    return cfg.native_path
  end
  return "nuntio"
end

--- Build the version 1 JSON request payload written to `nuntio transport --stdio` stdin.
---@param request NuntioResolvedRequest
---@param timeout_ms integer
---@param explicit_timeout boolean
---@return table
function M.build_payload(request, timeout_ms, explicit_timeout)
  local header_keys = vim.tbl_keys(request.headers or {})
  table.sort(header_keys)
  local headers = {}
  for _, k in ipairs(header_keys) do
    headers[#headers + 1] = { name = k, value = tostring(request.headers[k]) }
  end

  local payload = {
    version = M.PROTOCOL_VERSION,
    method = request.method,
    url = request.url,
    headers = headers,
    timeout_ms = timeout_ms,
    explicit_timeout = explicit_timeout,
  }

  if request.http_version and request.http_version ~= "" then
    payload.http_version = request.http_version
  end

  if request.body and request.body ~= "" then
    payload.body = {
      encoding = "base64",
      data = base64_encode(request.body),
    }
  end

  return payload
end

--- Parse Set-Cookie header values into the cookie map shape expected by response inspection.
---@param header_list { name: string, value: string }[]
---@return table<string, table>
local function parse_response_cookies(header_list)
  local cookies = {}
  for _, h in ipairs(header_list) do
    if h.name:lower() == "set-cookie" then
      local first_pair = h.value:match("^%s*([^;]+)")
      if first_pair then
        local cname, cval = first_pair:match("^%s*([^=]+)=(.*)$")
        if cname and cname ~= "" then
          local cookie = {
            name = Utils.trim(cname),
            value = Utils.trim(cval or ""),
            domain = "",
            path = "/",
            secure = false,
            include_subdomains = false,
            expires = "0",
          }
          for attr in h.value:gmatch(";%s*([^;]+)") do
            local ak, av = attr:match("^([^=]+)=?(.*)$")
            if ak then
              local lower_ak = Utils.trim(ak):lower()
              if lower_ak == "domain" then
                cookie.domain = Utils.trim(av)
              elseif lower_ak == "path" then
                cookie.path = Utils.trim(av)
              elseif lower_ak == "secure" then
                cookie.secure = true
              elseif lower_ak == "expires" then
                cookie.expires = Utils.trim(av)
              end
            end
          end
          cookies[cookie.name] = cookie
        end
      end
    end
  end
  return cookies
end

--- Build a `NuntioRawResponse` head structure from a protocol `headers` record.
---@param record table
---@return table
local function build_head_from_record(record)
  local status = tonumber(record.status) or 0
  local status_text = HTTP_STATUS_TEXT[status] or ""
  local http_version = record.http_version or "HTTP/1.1"
  local headers = {}
  local raw_lines = {
    status_text ~= "" and string.format("%s %d %s", http_version, status, status_text)
      or string.format("%s %d", http_version, status),
  }
  local decoded_list = {}

  for _, entry in ipairs(record.headers or {}) do
    if type(entry) == "table" and type(entry.name) == "string" and entry.value ~= nil then
      local val = tostring(entry.value)
      if entry.encoding == "base64" then
        val = base64_decode(val) or val
      end
      headers[entry.name:lower()] = val
      headers[entry.name] = val
      decoded_list[#decoded_list + 1] = { name = entry.name, value = val }
      raw_lines[#raw_lines + 1] = string.format("%s: %s", entry.name, val)
    end
  end
  raw_lines[#raw_lines + 1] = ""
  raw_lines[#raw_lines + 1] = ""

  return {
    status = status,
    status_text = status_text,
    http_version = http_version,
    headers = headers,
    raw_headers = table.concat(raw_lines, "\r\n"),
    cookies = parse_response_cookies(decoded_list),
  }
end

--- Execute a resolved request asynchronously through `nuntio transport --stdio`.
---@param request NuntioResolvedRequest
---@param on_complete fun(res: NuntioRawResponse|nil, err: string|nil)
---@param on_stream? fun(res: NuntioRawResponse)
---@return integer job_id
function M.execute(request, on_complete, on_stream)
  local valid, validation_err = M.validate_request(request)
  if not valid then
    vim.schedule(function()
      on_complete(nil, validation_err)
    end)
    return 0
  end

  local bin = M.resolve_binary()
  if vim.fn.executable(bin) ~= 1 then
    vim.schedule(function()
      on_complete(
        nil,
        string.format(
          "Native transport executable '%s' not found or not executable. Install 'nuntio' or configure opts.native_path.",
          bin
        )
      )
    end)
    return 0
  end

  local cfg = Config.get()
  local timeout_ms = request.timeout or cfg.timeout or 60000
  local explicit_timeout = request.timeout ~= nil
  local payload = M.build_payload(request, timeout_ms, explicit_timeout)
  local payload_json = vim.json.encode(payload)

  local response_cfg = (cfg.ui and cfg.ui.response) or {}
  local capture = EventStream.new(math.max(1, response_cfg.max_size or 1048576))
  local wants_stream = on_stream ~= nil and EventStream.requested(request.headers)

  local start_time = vim.uv.hrtime()
  job_counter = job_counter + 1
  local current_id = job_counter

  local pending_stdout = {}
  local stderr_chunks = {}
  local line_buf = ""
  local drain_scheduled = false
  local finished = false

  local response_head = nil
  local is_event_stream = false
  local end_record = nil
  local protocol_error = nil
  local update_timer = nil
  local job = nil

  local function emit_stream_update()
    update_timer = nil
    if finished or cancelled_jobs[current_id] or not response_head or not is_event_stream or not on_stream then
      return
    end
    local body, bytes = capture.read(true)
    on_stream(vim.tbl_extend("force", response_head, {
      body = body,
      stream = { state = "open", bytes = bytes },
      stats = {
        http_code = response_head.status,
        http_version = response_head.http_version,
        size_download = bytes,
      },
      verbose = "",
      duration_ms = (vim.uv.hrtime() - start_time) / 1e6,
      temp_files = {},
    }))
  end

  local function handle_line(line)
    if protocol_error or line == "" then
      return
    end
    local ok, record = pcall(vim.json.decode, line)
    if not ok or type(record) ~= "table" then
      protocol_error = "Invalid JSON line received from native transport"
      if job then pcall(function() job:kill("sigterm") end) end
      return
    end

    if record.version ~= M.PROTOCOL_VERSION then
      protocol_error = string.format(
        "Unsupported native transport protocol version '%s' (expected %d)",
        tostring(record.version),
        M.PROTOCOL_VERSION
      )
      if job then pcall(function() job:kill("sigterm") end) end
      return
    end

    if record.type == "headers" then
      response_head = build_head_from_record(record)
      is_event_stream = wants_stream and EventStream.is_response(response_head.status, response_head.headers)
      if is_event_stream then
        emit_stream_update()
      end
    elseif record.type == "chunk" then
      local data = record.data or ""
      if record.encoding == "base64" then
        local decoded = base64_decode(data)
        if decoded == nil then
          protocol_error = "Invalid base64 chunk received from native transport"
          if job then pcall(function() job:kill("sigterm") end) end
          return
        end
        data = decoded
      end
      if data ~= "" then
        capture.push(data)
        if is_event_stream and not update_timer then
          update_timer = vim.defer_fn(emit_stream_update, STREAM_UPDATE_INTERVAL)
        end
      end
    elseif record.type == "end" then
      end_record = record
    end
  end

  local function drain_stdout(flush_remainder)
    drain_scheduled = false
    if #pending_stdout > 0 then
      line_buf = line_buf .. table.concat(pending_stdout)
      pending_stdout = {}
    end

    local start_pos = 1
    while true do
      local nl = line_buf:find("\n", start_pos, true)
      if not nl then
        break
      end
      local line = line_buf:sub(start_pos, nl - 1):gsub("\r$", "")
      start_pos = nl + 1
      handle_line(line)
    end
    if start_pos > 1 then
      line_buf = line_buf:sub(start_pos)
    end

    if flush_remainder and line_buf ~= "" then
      local tail = line_buf:gsub("\r$", "")
      line_buf = ""
      handle_line(tail)
    end
  end

  local system_opts = {
    stdin = payload_json,
    text = false,
    stdout = function(_, chunk)
      if not chunk then return end
      pending_stdout[#pending_stdout + 1] = chunk
      if not drain_scheduled then
        drain_scheduled = true
        vim.schedule(function()
          if not finished then
            drain_stdout(false)
          end
        end)
      end
    end,
    stderr = function(_, chunk)
      if chunk then
        stderr_chunks[#stderr_chunks + 1] = chunk
      end
    end,
  }

  local ok_spawn, spawned = pcall(vim.system, { bin, "transport", "--stdio" }, system_opts, function(completed)
    local duration_ms = (vim.uv.hrtime() - start_time) / 1e6
    vim.schedule(function()
      finished = true
      if update_timer then
        update_timer:close()
        update_timer = nil
      end
      drain_stdout(true)

      local cancelled = cancelled_jobs[current_id]
      cancelled_jobs[current_id] = nil
      M.active_jobs[current_id] = nil

      local stderr_text = Utils.trim(table.concat(stderr_chunks))

      if protocol_error then
        on_complete(nil, protocol_error)
        return
      end

      local function finalize_response(stream_state)
        local body, bytes = capture.read(is_event_stream)
        local total_bytes = (end_record and tonumber(end_record.body_bytes)) or bytes
        local timing = end_record and end_record.timing
        local total_ms = (timing and tonumber(timing.total_ms)) or duration_ms
        local headers_ms = timing and tonumber(timing.headers_ms)

        local res = vim.tbl_extend("force", response_head, {
          body = body,
          duration_ms = total_ms,
          stats = {
            http_code = response_head.status,
            http_version = response_head.http_version,
            size_download = total_bytes,
            time_starttransfer = headers_ms and (headers_ms / 1000) or nil,
            time_total = total_ms / 1000,
          },
          verbose = stderr_text,
          temp_files = {},
        })
        if is_event_stream then
          res.stream = {
            state = stream_state,
            bytes = total_bytes,
          }
        end
        return res
      end

      if cancelled then
        if is_event_stream and response_head then
          on_complete(finalize_response("cancelled"), nil)
        else
          on_complete(nil, "Request cancelled")
        end
        return
      end

      if end_record then
        if end_record.state == "closed" and response_head then
          on_complete(finalize_response("closed"), nil)
          return
        elseif end_record.state == "cancelled" then
          if is_event_stream and response_head then
            on_complete(finalize_response("cancelled"), nil)
          else
            on_complete(nil, end_record.message or "Request cancelled")
          end
          return
        else
          if is_event_stream and response_head then
            on_complete(finalize_response("error"), nil)
          else
            local err_msg = end_record.message
            if not err_msg or err_msg == "" then
              err_msg = stderr_text ~= "" and stderr_text or "Native transport error"
            end
            on_complete(nil, err_msg)
          end
          return
        end
      end

      -- Unexpected process exit without an `end` record is an interruption.
      if is_event_stream and response_head then
        on_complete(finalize_response("error"), nil)
      else
        local err_msg = stderr_text ~= "" and stderr_text
          or string.format("Native transport interrupted (exit code %d)", completed.code)
        on_complete(nil, err_msg)
      end
    end)
  end)

  if not ok_spawn or not spawned then
    vim.schedule(function()
      on_complete(nil, string.format("Failed to start native transport '%s': %s", bin, tostring(spawned)))
    end)
    return 0
  end

  job = spawned
  M.active_jobs[current_id] = job
  return current_id
end

--- Cancel a single active native transport job
---@param id integer
function M.cancel(id)
  local job = M.active_jobs[id]
  if job then
    cancelled_jobs[id] = true
    pcall(function() job:kill("sigterm") end)
    M.active_jobs[id] = nil
  end
end

--- Cancel all active native transport jobs
function M.cancel_all()
  for id in pairs(M.active_jobs) do
    M.cancel(id)
  end
end

return M
