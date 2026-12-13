local Config = require("nuntio.config")
local EventStream = require("nuntio.transport.event_stream")
local Grpc = require("nuntio.grpc")
local Utils = require("nuntio.utils")

local M = {}

--- Active curl jobs (for cancellation)
---@type table<integer, vim.SystemObj>
M.active_jobs = {}
local job_counter = 0
local cancelled_jobs = {}
local STREAM_STATS_PREFIX = "NUNTIO_CURL_STATS "
local STREAM_UPDATE_INTERVAL = 40

---@class NuntioEventStream
---@field state "open"|"closed"|"cancelled"|"error"
---@field bytes integer Total response body bytes received

---@class NuntioRawResponse
---@field status number
---@field status_text string
---@field http_version? string Captured HTTP protocol version (e.g. "HTTP/1.1", "HTTP/2", "HTTP/3")
---@field raw_headers string
---@field headers table<string, string>
---@field cookies table<string, table>
---@field body string
---@field stats table
---@field verbose string
---@field duration_ms number
---@field temp_files string[]
---@field stream? NuntioEventStream

--- Get path for cookie jar
---@param custom_path? string
---@return string
local function get_cookie_jar_path(custom_path)
  if custom_path and custom_path ~= "" then
    return custom_path
  end
  local data_dir = vim.fn.stdpath("data")
  return vim.fs.joinpath(data_dir, "nuntio_cookies.jar")
end
M.get_cookie_jar_path = get_cookie_jar_path

--- Parse Netscape cookie file into table
---@param cookie_file string
---@return table<string, table>
local function parse_cookie_file(cookie_file)
  local cookies = {}
  local content = Utils.read_file(cookie_file)
  if not content then return cookies end

  for _, line in ipairs(Utils.split_lines(content)) do
    line = Utils.trim(line)
    if line ~= "" and not line:match("^#%s") then
      local parts = Utils.split(line, "\t")
      if #parts >= 7 then
        local name = parts[6]
        cookies[name] = {
          domain = parts[1],
          include_subdomains = parts[2] == "TRUE",
          path = parts[3],
          secure = parts[4] == "TRUE",
          expires = parts[5],
          name = name,
          value = parts[7],
        }
      end
    end
  end
  return cookies
end
M.parse_cookie_file = parse_cookie_file

--- Parse HTTP raw headers into status, status_text, headers map, and captured HTTP protocol version.
--- Handles redirect chains by keeping the last header block.
---@param raw_headers string
---@return number status, string status_text, table<string, string> headers, string|nil http_version
local function parse_raw_headers(raw_headers)
  local headers = {}
  local status = 0
  local status_text = ""
  local http_version = nil

  if not raw_headers or raw_headers == "" then
    return status, status_text, headers, http_version
  end

  -- A header dump can contain interim responses, redirects, and trailers.
  local blocks = {}
  local current_block = {}

  for _, line in ipairs(Utils.split_lines(raw_headers)) do
    line = Utils.trim(line)
    if line == "" then
      if #current_block > 0 then
        table.insert(blocks, current_block)
        current_block = {}
      end
    else
      table.insert(current_block, line)
    end
  end
  if #current_block > 0 then
    table.insert(blocks, current_block)
  end

  local last_block = blocks[#blocks] or {}
  for i = #blocks, 1, -1 do
    if blocks[i][1]:match("^HTTP/") then
      last_block = blocks[i]
      break
    end
  end

  for i, line in ipairs(last_block) do
    if i == 1 and line:match("^HTTP/") then
      local proto, code, text = line:match("^(HTTP/[%d%.]+)%s+(%d+)%s*(.*)$")
      if code then
        http_version = proto
        status = tonumber(code) or 0
        status_text = text or ""
      end
    else
      local k, v = line:match("^([%w_%-]+)%s*:%s*(.*)$")
      if k then
        headers[k:lower()] = v
        headers[k] = v
      end
    end
  end

  return status, status_text, headers, http_version
end
M.parse_raw_headers = parse_raw_headers

--- Build curl command line arguments
---@param request NuntioResolvedRequest
---@param headers_file string
---@param body_file? string
---@param resp_body_file? string
---@param stream_output? boolean Send the unbuffered body to stdout and stats to stderr
---@return string[] argv
function M.build_args(request, headers_file, body_file, resp_body_file, stream_output)
  local cfg = Config.get()
  local args = { cfg.curl_path or "curl", "-s", "-S" }

  -- 1. Headers dump file
  table.insert(args, "-D")
  table.insert(args, headers_file)

  -- 2. Response body output file
  if resp_body_file then
    table.insert(args, "-o")
    table.insert(args, resp_body_file)
  elseif stream_output then
    table.insert(args, "--no-buffer")
    table.insert(args, "-o")
    table.insert(args, "-")
  end

  -- 3. Stats output in JSON format
  table.insert(args, "-w")
  table.insert(args, stream_output and ("%{stderr}\\n" .. STREAM_STATS_PREFIX .. "%{json}") or "%{json}")

  -- 4. Verbose trace to stderr
  table.insert(args, "-v")

  -- 5. HTTP Method
  table.insert(args, "-X")
  table.insert(args, request.method)

  -- 5. HTTP version if specified
  if request.http_version then
    if request.http_version == "HTTP/2" then
      table.insert(args, "--http2")
    elseif request.http_version == "HTTP/3" then
      table.insert(args, "--http3")
    elseif request.http_version == "HTTP/1.1" then
      table.insert(args, "--http1.1")
    end
  end

  -- 6. Headers
  local is_multipart = false
  local ct_key = nil
  for k, v in pairs(request.headers or {}) do
    if k:lower() == "content-type" and v:lower():match("multipart/form%-data") then
      is_multipart = true
      ct_key = k
      break
    end
  end

  local trimmed_body = Utils.trim(request.body or "")
  local is_raw_multipart = is_multipart and (trimmed_body:match("^%-%-") ~= nil or (ct_key and request.headers[ct_key]:match("boundary=")))
  local is_simplified_multipart = is_multipart and not is_raw_multipart and trimmed_body ~= ""

  for k, v in pairs(request.headers) do
    if not (is_simplified_multipart and k:lower() == "content-type") then
      table.insert(args, "-H")
      table.insert(args, string.format("%s: %s", k, v))
    end
  end

  -- 7. Cookies handling
  local use_cookies = true
  local cookie_jar = nil
  if request.metadata["no-cookie-jar"] then
    use_cookies = false
  end
  if request.metadata["cookie-jar"] and request.metadata["cookie-jar"][1] then
    cookie_jar = request.metadata["cookie-jar"][1]
  end

  if use_cookies then
    local jar_path = get_cookie_jar_path(cookie_jar)
    table.insert(args, "-b")
    table.insert(args, jar_path)
    table.insert(args, "-c")
    table.insert(args, jar_path)
  end

  -- 8. Custom curl flags from metadata: # @curl-<flag> [args...]
  for meta_k, meta_vals in pairs(request.metadata) do
    if meta_k:match("^curl%-") then
      local flag = meta_k:sub(6)
      local prefix = (#flag == 1) and "-" or "--"
      for _, val in ipairs(meta_vals) do
        table.insert(args, prefix .. flag)
        if val and val ~= "" then
          table.insert(args, val)
        end
      end
    end
  end

  -- 9. Additional curl arguments from user config
  if cfg.additional_curl_args and #cfg.additional_curl_args > 0 then
    for _, arg in ipairs(cfg.additional_curl_args) do
      table.insert(args, arg)
    end
  end

  -- 10. Body or Multipart Form fields
  if is_simplified_multipart then
    for _, line in ipairs(Utils.split_lines(request.body)) do
      line = Utils.trim(line)
      if line ~= "" and not line:match("^[#%/]") then
        local k, v = line:match("^([%w_%-%[%]%.]+)%s*[=:]%s*(.*)$")
        if k and v then
          v = Utils.trim(v)
          local file_path = nil
          local mime_type = nil
          if v:match("^<") then
            local raw_path = Utils.trim(v:sub(2))
            local p, t = raw_path:match("^(.-);%s*type=(.*)$")
            if p and t then
              raw_path = Utils.trim(p)
              mime_type = Utils.trim(t)
            end
            file_path = raw_path
          elseif v:match("^@") then
            local raw_path = Utils.trim(v:sub(2))
            local p, t = raw_path:match("^(.-);%s*type=(.*)$")
            if p and t then
              raw_path = Utils.trim(p)
              mime_type = Utils.trim(t)
            end
            file_path = raw_path
          end

          if file_path then
            if not vim.fs.normalize(file_path):match("^/") and request.buffer_dir then
              file_path = vim.fs.normalize(vim.fs.joinpath(request.buffer_dir, file_path))
            end
            local field_val = "@" .. file_path
            if mime_type then
              field_val = field_val .. ";type=" .. mime_type
            end
            table.insert(args, "-F")
            table.insert(args, k .. "=" .. field_val)
          else
            table.insert(args, "-F")
            table.insert(args, k .. "=" .. v)
          end
        end
      end
    end
  elseif body_file then
    table.insert(args, "--data-binary")
    table.insert(args, "@" .. body_file)
  end

  -- 11. Target URL
  table.insert(args, request.url)

  return args
end

--- Execute a resolved request asynchronously
---@param request NuntioResolvedRequest
---@param on_complete fun(res: NuntioRawResponse|nil, err: string|nil)
---@param on_stream? fun(res: NuntioRawResponse) Receives updates for an SSE response
---@return integer job_id
function M.execute(request, on_complete, on_stream)
  if Grpc.is_grpc(request) then
    vim.schedule(function()
      on_complete(nil, 'gRPC requires transport = "native" and the nuntio binary.')
    end)
    return 0
  end
  local cfg = Config.get()
  local stream_output = on_stream ~= nil and EventStream.requested(request.headers)
  local timeout = request.timeout or cfg.timeout or 60000
  local temp_dir = vim.fn.tempname()
  vim.fn.mkdir(temp_dir, "p")

  local headers_file = vim.fs.joinpath(temp_dir, "headers.txt")
  local resp_body_file = not stream_output and vim.fs.joinpath(temp_dir, "response.bin") or nil
  local body_file = nil
  local temp_files = { headers_file, resp_body_file }

  local is_multipart = false
  for k, v in pairs(request.headers or {}) do
    if k:lower() == "content-type" and v:lower():match("multipart/form%-data") then
      is_multipart = true
      break
    end
  end
  local trimmed_body = Utils.trim(request.body or "")
  local is_raw_multipart = is_multipart and (trimmed_body:match("^%-%-") ~= nil or (request.headers["Content-Type"] and request.headers["Content-Type"]:match("boundary=")))
  local is_simplified_multipart = is_multipart and not is_raw_multipart and trimmed_body ~= ""

  if request.body and request.body ~= "" and not is_simplified_multipart then
    body_file = vim.fs.joinpath(temp_dir, "body.bin")
    Utils.write_file(body_file, request.body)
    table.insert(temp_files, body_file)
  end

  local args = M.build_args(request, headers_file, body_file, resp_body_file, stream_output)

  local start_time = vim.uv.hrtime()
  job_counter = job_counter + 1
  local current_id = job_counter

  local function read_head()
    local raw_headers = Utils.read_file(headers_file) or ""
    local status, status_text, headers, http_version = parse_raw_headers(raw_headers)
    return {
      status = status,
      status_text = status_text,
      headers = headers,
      http_version = http_version,
      raw_headers = raw_headers,
    }
  end

  local function stream_established(head)
    return head.raw_headers:match("\r?\n\r?\n$") ~= nil and EventStream.is_response(head.status, head.headers)
  end

  local system_opts = { text = false, timeout = timeout }
  local capture, update_stream, update_timer, deadline_timer
  local finished, timed_out = false, false

  if stream_output then
    local response_cfg = (cfg.ui and cfg.ui.response) or {}
    capture = EventStream.new(math.max(1, response_cfg.max_size or 1048576))
    system_opts.timeout = nil
    local response_head
    local received_body = false

    update_stream = function()
      update_timer = nil
      if finished or cancelled_jobs[current_id] then return end
      if not response_head then
        local head = read_head()
        if not stream_established(head) then
          -- Redirect or proxy headers may arrive before the final response head.
          if not received_body or head.status < 200 then
            update_timer = vim.defer_fn(update_stream, STREAM_UPDATE_INTERVAL)
          end
          return
        end
        response_head = head
      end

      local body, bytes = capture.read(true)
      on_stream(vim.tbl_extend("force", response_head, {
        body = body,
        cookies = {},
        stream = { state = "open", bytes = bytes },
        stats = { size_download = bytes },
        verbose = "",
        duration_ms = (vim.uv.hrtime() - start_time) / 1e6,
        temp_files = temp_files,
      }))
    end

    system_opts.stdout = function(_, chunk)
      if not chunk then return end
      received_body = true
      capture.push(chunk)
      if response_head and not update_timer then
        -- Batch redraws when multiple chunks arrive close together.
        update_timer = vim.defer_fn(update_stream, STREAM_UPDATE_INTERVAL)
      end
    end
  end

  local job = vim.system(args, system_opts, function(completed)
    finished = true
    if update_timer then update_timer:close() end
    if deadline_timer then deadline_timer:close() end
    local cancelled = cancelled_jobs[current_id]
    cancelled_jobs[current_id] = nil
    M.active_jobs[current_id] = nil
    local duration_ms = (vim.uv.hrtime() - start_time) / 1e6

    vim.schedule(function()
      local res = read_head()
      local raw_stdout = completed.stdout or ""
      local raw_stderr = completed.stderr or ""

      res.cookies = parse_cookie_file(get_cookie_jar_path())
      res.duration_ms = duration_ms
      res.temp_files = temp_files
      if stream_output then
        local trace, stats_json = raw_stderr:match("^(.*)\n" .. STREAM_STATS_PREFIX .. "([^\n]*)$")
        if trace then raw_stderr, raw_stdout = trace, stats_json end
      end
      res.verbose = raw_stderr

      res.stats = {}
      if raw_stdout ~= "" then
        local ok, parsed = pcall(vim.json.decode, raw_stdout)
        if ok and type(parsed) == "table" then
          res.stats = parsed
          if res.status == 0 and parsed.http_code then
            res.status = tonumber(parsed.http_code) or 0
          end
          if not res.http_version and parsed.http_version and parsed.http_version ~= "" and tostring(parsed.http_version) ~= "0" then
            local hv = tostring(parsed.http_version)
            res.http_version = hv:match("^HTTP/") and hv or ("HTTP/" .. hv)
          end
        end
      end

      if capture then
        local is_event_stream = EventStream.is_response(res.status, res.headers)
        local body, bytes = capture.read(is_event_stream)
        res.body = body
        if is_event_stream then
          local state = "closed"
          if cancelled then
            state = "cancelled"
          elseif completed.code ~= 0 or (completed.signal or 0) ~= 0 then
            state = "error"
          end
          res.stream = { state = state, bytes = bytes }
          res.stats.size_download = res.stats.size_download or bytes
        end
      else
        res.body = Utils.read_file(resp_body_file) or ""
      end

      -- Clean up temp files
      for _, f in ipairs(temp_files) do
        pcall(vim.fn.delete, f)
      end
      pcall(vim.fn.delete, temp_dir, "rf")

      if completed.code ~= 0 and res.status == 0 then
        local err_msg = raw_stderr ~= "" and raw_stderr or string.format("curl exited with code %d", completed.code)
        -- vim.system signals its own timeout with exit code 124
        if completed.code == 124 or timed_out then
          err_msg = string.format("request timed out after %dms", timeout)
        end
        on_complete(nil, err_msg)
        return
      end

      on_complete(res, nil)
    end)
  end)

  M.active_jobs[current_id] = job
  if update_stream then
    -- Open quiet streams as soon as curl writes their headers, before any body arrives.
    update_timer = vim.defer_fn(update_stream, STREAM_UPDATE_INTERVAL)
  end
  if stream_output and timeout > 0 then
    deadline_timer = vim.defer_fn(function()
      deadline_timer = nil
      if not M.active_jobs[current_id] then return end
      local head = read_head()
      -- The default deadline still covers failures to establish an SSE response.
      if not request.timeout and stream_established(head) then return end
      timed_out = true
      pcall(function() job:kill("sigterm") end)
    end, timeout)
  end
  return current_id
end

--- Cancel a single active job
---@param id integer Job id returned by M.execute
function M.cancel(id)
  local job = M.active_jobs[id]
  if job then
    cancelled_jobs[id] = true
    pcall(function() job:kill("sigterm") end)
    M.active_jobs[id] = nil
  end
end

--- Cancel all active jobs
function M.cancel_all()
  for id in pairs(M.active_jobs) do
    M.cancel(id)
  end
end

return M
