local Config = require("nuntio.config")
local Env = require("nuntio.env")
local Format = require("nuntio.ui.format")
local Grpc = require("nuntio.grpc")
local Inlay = require("nuntio.ui.inlay")
local JsonPath = require("nuntio.parser.jsonpath")
local Processors = require("nuntio.processors")
local Request = require("nuntio.request")
local RequestId = require("nuntio.request_id")
local RequestIndex = require("nuntio.parser.request_index")
local RequestVars = require("nuntio.parser.request_vars")
local Session = require("nuntio.ui.session")
local Store = require("nuntio.store")
local Transport = require("nuntio.transport")
local View = require("nuntio.ui.view")

local M = {}

--- Determine whether a completed prerequisite response failed the dependency gate.
--- Prerequisites with explicit `# @assert` directives are judged by their assertions;
--- otherwise HTTP requires status < 400 and gRPC requires status OK (0).
---@param resp NuntioStoredResponse|nil
---@return boolean
local function prereq_failed(resp)
  if not resp then
    return true
  end
  if resp.assertions and resp.assertions.total > 0 then
    return resp.assertions.failed > 0
  end
  if Grpc.is_grpc(resp) then
    local code = resp.grpc_status ~= nil and resp.grpc_status or resp.status
    return code ~= 0
  end
  return (tonumber(resp.status) or 0) >= 400
end

--- Choose the cleanest line for inline execution status:
--- prefer the block's `### Heading` line when present, otherwise the HTTP method line.
---@param bufnr integer
---@param block NuntioBlock
---@param fallback_line integer
---@return integer
local function resolve_status_line(bufnr, block, fallback_line)
  if bufnr and bufnr > 0 and vim.api.nvim_buf_is_valid(bufnr) and block.start_line then
    local line = vim.api.nvim_buf_get_lines(bufnr, block.start_line - 1, block.start_line, false)[1]
    if line and line:match("^%s*###") then
      return block.start_line
    end
  end
  return fallback_line
end

--- Prompt for interactive variables: # @prompt or # @secret
---@param block NuntioBlock
local function handle_prompts(block)
  if block.metadata["prompt"] then
    for _, item in ipairs(block.metadata["prompt"]) do
      local var_name, prompt_text = item:match("^([%w_%-]+)%s*(.*)$")
      if var_name then
        prompt_text = (prompt_text ~= "") and prompt_text or ("Enter " .. var_name .. ": ")
        local val = vim.fn.input(prompt_text)
        if val and val ~= "" then
          Store.set_global(var_name, val)
        end
      end
    end
  end

  if block.metadata["secret"] then
    for _, item in ipairs(block.metadata["secret"]) do
      local var_name, prompt_text = item:match("^([%w_%-]+)%s*(.*)$")
      if var_name then
        prompt_text = (prompt_text ~= "") and prompt_text or ("Enter secret " .. var_name .. ": ")
        local val = vim.fn.inputsecret(prompt_text)
        if val and val ~= "" then
          Store.set_secret(var_name, val)
        end
      end
    end
  end
end

--- Execute a single request block
---@param block NuntioBlock
---@param doc_vars table<string, string>
---@param bufnr integer
---@param buffer_dir string
---@param shared_block? NuntioBlock
---@param on_complete? fun(success: boolean, resp: NuntioStoredResponse|nil)
---@param all_blocks? NuntioBlock[]
---@param chain_ctx? table
function M.run_block(block, doc_vars, bufnr, buffer_dir, shared_block, on_complete, all_blocks, chain_ctx, request_ctx)
  if block.is_shared and block.url == "" then
    if on_complete then on_complete(true, nil) end
    return
  end

  all_blocks = all_blocks or { block }
  local source_key, source_filepath, source_rel_path = RequestId.source_for_buffer(bufnr)
  local source_context = {
    source_key = source_key,
    filepath = source_filepath,
    rel_path = source_rel_path,
  }
  request_ctx = request_ctx or {
    index = RequestIndex.build(all_blocks, source_key),
    all_blocks = all_blocks,
    bufnr = bufnr,
    source = source_context,
  }
  request_ctx.source = request_ctx.source or source_context

  -- Validate the complete graph before any prerequisite or target HTTP call.
  if not (chain_ctx and (chain_ctx.is_prereq or chain_ctx.skip_dependency_validation)) then
    local env_vars = Env.resolve(buffer_dir, bufnr)
    local variable_context = {
      doc_vars = doc_vars,
      env_vars = env_vars,
      globals = Store.globals,
      shared_block = shared_block,
    }
    local prereqs, err = RequestVars.resolve_dependency_order(
      block,
      all_blocks,
      buffer_dir,
      request_ctx,
      shared_block,
      variable_context
    )
    if err then
      vim.notify("Nuntio: Cannot execute request. " .. err, vim.log.levels.ERROR)
      if on_complete then on_complete(false, nil) end
      return
    end

    -- Preflight transport check: if target or any required prerequisite is gRPC and curl
    -- is configured, fail immediately before executing any prerequisite network calls.
    if Transport.get_name() ~= "native" then
      local needs_grpc = Grpc.is_grpc(block)
      if not needs_grpc and prereqs and Config.get().auto_run_dependencies ~= false then
        for _, p in ipairs(prereqs) do
          if Grpc.is_grpc(p) then
            needs_grpc = true
            break
          end
        end
      end
      if needs_grpc then
        Inlay.set_error(bufnr, resolve_status_line(bufnr, block, block.icon_line), Transport.GRPC_REQUIRES_NATIVE_ERR)
        vim.notify("Nuntio: " .. Transport.GRPC_REQUIRES_NATIVE_ERR, vim.log.levels.ERROR)
        if on_complete then on_complete(false, nil) end
        return
      end
    end

    if prereqs and #prereqs > 0 and Config.get().auto_run_dependencies ~= false then
      local chain_id = "ch_" .. tostring(os.time()) .. "_" .. tostring(math.random(1000, 9999))
      local total_steps = #prereqs + 1
      local chain_steps = {}

      local names = {}
      for _, p in ipairs(prereqs) do
        table.insert(names, "'" .. (p.name or ("line " .. p.start_line)) .. "'")
      end
      vim.notify("nuntio: auto-running prerequisite(s) " .. table.concat(names, ", ") .. "...", vim.log.levels.INFO)

      local function run_prereq_step(idx)
        if idx > #prereqs then
          local target_chain_ctx = {
            id = chain_id,
            step = total_steps,
            total = total_steps,
            steps = chain_steps,
          }
          target_chain_ctx.skip_dependency_validation = true
          M.run_block(block, doc_vars, bufnr, buffer_dir, shared_block, on_complete, all_blocks, target_chain_ctx, request_ctx)
          return
        end

        local p_block = prereqs[idx]
        local p_chain_ctx = {
          id = chain_id,
          step = idx,
          total = total_steps,
          steps = chain_steps,
          is_prereq = true,
        }

        M.run_block(p_block, doc_vars, bufnr, buffer_dir, shared_block, function(success, resp)
          if not success or prereq_failed(resp) then
            local status_desc = resp and Format.format_status(resp, false) or "err"
            vim.notify(string.format("Nuntio: prerequisite '%s' failed (%s). Aborted chain.", p_block.name or "prereq", status_desc), vim.log.levels.ERROR)
            if on_complete then on_complete(false, nil) end
            return
          end

          -- Record exported variables
          local exported = {}
          if p_block.name then
            local refs = RequestVars.get_block_variable_references(block, all_blocks, buffer_dir)
            local expr_list = refs[p_block.name] or {}
            for _, expr in ipairs(expr_list) do
              local val = RequestVars.resolve(expr, nil, request_ctx)
              if val == nil then
                val = Store.get_global(expr)
              end
              if val ~= nil then
                exported[expr] = val
              end
            end
          end

          table.insert(chain_steps, {
            step = idx,
            name = p_block.name or ("step_" .. idx),
            protocol = resp and resp.protocol or p_block.protocol or "http",
            method = p_block.method or "GET",
            url = p_block.url or "",
            status = resp and resp.status or 0,
            status_text = resp and resp.status_text or "",
            grpc_status = resp and resp.grpc_status or nil,
            grpc_status_name = resp and resp.grpc_status_name or nil,
            time = resp and resp.time or 0,
            size = resp and resp.stats and resp.stats.size_download or (resp and resp.body and #resp.body or 0),
            is_prereq = true,
            exported = exported,
          })

          if resp then
            resp.chain = {
              id = chain_id,
              step = idx,
              total = total_steps,
              steps = vim.deepcopy(chain_steps),
            }
          end

          run_prereq_step(idx + 1)
        end, all_blocks, p_chain_ctx, request_ctx)
      end

      run_prereq_step(1)
      return
    elseif Config.get().auto_run_dependencies == false then
      local required = {}
      for _, reference in ipairs(RequestVars.get_request_references(block, buffer_dir, shared_block)) do
        required[reference.name] = true
      end
      for _, dependency in ipairs(RequestVars.get_block_dependencies(block, all_blocks, buffer_dir)) do
        required[dependency] = required[dependency] or false
      end
      for dependency, is_request_ref in pairs(required) do
        local available = Store.get_by_name(dependency, request_ctx) ~= nil
        if not is_request_ref then available = available or Store.get_global(dependency) ~= nil end
        if not available then
          vim.notify(string.format("Nuntio: Cannot execute request. Referenced request or variable '%s' has not been executed yet.", dependency), vim.log.levels.ERROR)
          if on_complete then on_complete(false, nil) end
          return
        end
      end
    end
  end

  handle_prompts(block)

  local resolved = Request.resolve(block, doc_vars, buffer_dir, bufnr, shared_block, {
    chain = chain_ctx and chain_ctx.owns and chain_ctx or nil,
    request_ctx = request_ctx,
  })
  local valid, validation_errors = Request.validate_resolved(resolved)
  if not valid then
    local details = {}
    for _, validation_error in ipairs(validation_errors) do
      details[#details + 1] = validation_error.message or "Unresolved request reference"
    end
    local message = table.concat(details, "; ")
    Inlay.set_error(bufnr, resolve_status_line(bufnr, block, resolved.icon_line), message)
    vim.notify("Nuntio: Cannot execute request. " .. message, vim.log.levels.ERROR)
    if on_complete then on_complete(false, nil) end
    return
  end
  local status_line = resolve_status_line(bufnr, block, resolved.icon_line)
  local request_ref = RequestId.from_block(block, bufnr, all_blocks, resolved.url, request_ctx.source)

  -- Set loading inlay indicator
  Inlay.set_loading(bufnr, status_line)

  -- Save last request for replay (preserve originating metadata)
  Store.last_request = {
    block = block,
    doc_vars = doc_vars,
    bufnr = bufnr,
    buffer_dir = buffer_dir,
    shared_block = shared_block,
    all_blocks = all_blocks,
  }

  -- Mark execution started (clears prior dismissal only when user starts a new run)
  Session.on_request_started()

  local live_response
  local request_snapshot = {
    protocol = resolved.protocol or "http",
    method = resolved.method,
    url = resolved.url,
    headers = vim.deepcopy(resolved.headers or {}),
    metadata_entries = resolved.metadata_entries and vim.deepcopy(resolved.metadata_entries) or nil,
    body = resolved.body or "",
  }

  local function build_response(raw_res)
    local proto = raw_res.protocol or resolved.protocol or "http"
    return {
      id = live_response and live_response.id or Store.next_id(),
      name = resolved.name,
      protocol = proto,
      method = resolved.method,
      url = resolved.url,
      status = raw_res.status,
      status_text = raw_res.status_text,
      grpc_status = raw_res.grpc_status,
      grpc_status_name = raw_res.grpc_status_name,
      grpc_message = raw_res.grpc_message,
      http_status = raw_res.http_status,
      http_version = raw_res.http_version,
      initial_metadata = raw_res.initial_metadata,
      trailers = raw_res.trailers,
      headers = raw_res.headers,
      raw_headers = raw_res.raw_headers,
      cookies = raw_res.cookies or {},
      body = raw_res.body,
      raw_body = raw_res.body,
      time = raw_res.duration_ms,
      stats = raw_res.stats,
      verbose = raw_res.verbose,
      stream = raw_res.stream,
      secret_values = resolved.secret_values,
      timestamp = os.time(),
      env = Env.get_current_env(bufnr),
      request_ref = request_ref,
      request_snapshot = request_snapshot,
    }
  end

  Transport.execute(resolved, function(raw_res, err)
    Session.on_request_finished()

    if err or not raw_res then
      Inlay.set_error(bufnr, status_line, err or "Request failed")
      vim.notify(string.format("Nuntio error: %s", err or "unknown error"), vim.log.levels.ERROR)
      if on_complete then on_complete(false, nil) end
      return
    end

    -- Build StoredResponse (supports single JSON objects and server-streaming NDJSON)
    local decoded_json = nil
    if raw_res.body and raw_res.body ~= "" then
      local j = JsonPath.decode_json_or_ndjson(raw_res.body)
      if type(j) == "table" then
        decoded_json = j
      end
    end

    ---@type NuntioStoredResponse
    local stored = build_response(raw_res)
    stored.json = decoded_json

    -- Record chain metadata if this execution was part of an auto-run chain
    if chain_ctx then
      local injected = {}
      if chain_ctx.step == chain_ctx.total then
        local refs = RequestVars.get_block_variable_references(block, all_blocks, buffer_dir)
        for _, expr_list in pairs(refs) do
          for _, expr in ipairs(expr_list) do
            local val = RequestVars.resolve(expr, nil, request_ctx)
            if val == nil then
              val = Store.get_global(expr)
            end
            if val ~= nil then
              injected[expr] = val
            end
          end
        end

        table.insert(chain_ctx.steps, {
          step = chain_ctx.total,
          name = resolved.name or "target",
          protocol = stored.protocol,
          method = resolved.method,
          url = resolved.url,
          status = raw_res.status,
          status_text = raw_res.status_text,
          grpc_status = raw_res.grpc_status,
          grpc_status_name = raw_res.grpc_status_name,
          time = raw_res.duration_ms,
          size = raw_res.stats and raw_res.stats.size_download or #raw_res.body,
          is_prereq = false,
          injected = injected,
        })
      end

      stored.chain = {
        id = chain_ctx.id,
        step = chain_ctx.step,
        total = chain_ctx.total,
        steps = vim.deepcopy(chain_ctx.steps),
      }
    else
      -- Check if current block references upstream requests in Store
      local refs = RequestVars.get_block_variable_references(block, all_blocks, buffer_dir)
      local upstream_steps = {}
      local total_injected = {}

      for dep_name, expr_list in pairs(refs) do
        local up_resp = Store.get_by_name(dep_name, request_ctx)
        if up_resp then
          local exported = {}
          for _, expr in ipairs(expr_list) do
            local val = RequestVars.resolve(expr, nil, request_ctx)
            if val == nil then
              val = Store.get_global(expr)
            end
            if val ~= nil then
              exported[expr] = val
              total_injected[expr] = val
            end
          end

          table.insert(upstream_steps, {
            step = #upstream_steps + 1,
            name = up_resp.name or dep_name,
            protocol = up_resp.protocol or "http",
            method = up_resp.method,
            url = up_resp.url,
            status = up_resp.status,
            status_text = up_resp.status_text,
            grpc_status = up_resp.grpc_status,
            grpc_status_name = up_resp.grpc_status_name,
            time = up_resp.time,
            size = up_resp.stats and up_resp.stats.size_download or (up_resp.body and #up_resp.body or 0),
            is_prereq = true,
            exported = exported,
          })
        end
      end

      if #upstream_steps > 0 then
        local chain_id = "ch_" .. tostring(os.time()) .. "_" .. tostring(math.random(1000, 9999))
        local all_steps = {}
        for _, s in ipairs(upstream_steps) do
          table.insert(all_steps, s)
        end
        table.insert(all_steps, {
          step = #all_steps + 1,
          name = resolved.name or "target",
          protocol = stored.protocol,
          method = resolved.method,
          url = resolved.url,
          status = raw_res.status,
          status_text = raw_res.status_text,
          grpc_status = raw_res.grpc_status,
          grpc_status_name = raw_res.grpc_status_name,
          time = raw_res.duration_ms,
          size = raw_res.stats and raw_res.stats.size_download or #raw_res.body,
          is_prereq = false,
          injected = total_injected,
        })

        stored.chain = {
          id = chain_id,
          step = #all_steps,
          total = #all_steps,
          steps = all_steps,
        }

        -- Also link chain to upstream responses in Store
        for dep_name, _ in pairs(refs) do
          local up_resp = Store.get_by_name(dep_name, request_ctx)
          if up_resp then
            up_resp.chain = stored.chain
          end
        end
      end
    end

    local interrupted = stored.stream and stored.stream.state ~= "closed"
    if interrupted then
      local stream_label = stored.stream.kind == "grpc" and "gRPC stream" or "Event stream"
      local message = stored.stream.state == "cancelled"
        and (stream_label .. " cancelled")
        or (stream_label .. " interrupted")
      Inlay.set_error(bufnr, status_line, message)
    else
      Processors.process(resolved, stored)
      Inlay.set_done(bufnr, status_line, raw_res.status, raw_res.duration_ms, stored.assertions, stored)
    end

    -- Save in store
    Store.add_response(stored, request_snapshot)
    Session.prune_filters()

    -- Hand off response to UI controller (respects auto_open, focus_on_run, and dismissal)
    if live_response then
      View.on_stream_updated(stored)
    else
      View.on_response_received(stored)
    end

    if on_complete then
      on_complete(not interrupted, stored)
    end
  end, function(raw_res)
    local response = build_response(raw_res)
    if live_response then
      View.on_stream_updated(response)
    else
      View.on_response_received(response)
    end
    live_response = response
  end)
end

--- Run queue of multiple blocks sequentially
---@param queue NuntioBlock[]
---@param doc_vars table<string, string>
---@param bufnr integer
---@param buffer_dir string
---@param shared_block? NuntioBlock
---@param on_finished? fun(results?: table[])
---@param all_blocks? NuntioBlock[] Full semantic document, defaults to queue
function M.run_queue(queue, doc_vars, bufnr, buffer_dir, shared_block, on_finished, all_blocks)
  local idx = 1
  local results = {}

  local function step()
    if idx > #queue then
      if #results > 1 then
        local succeeded = 0
        local total_time = 0
        local assert_total, assert_passed = 0, 0
        for _, r in ipairs(results) do
          -- Requests with assertions are judged by them (e.g. `status == 404`)
          local passed
          if r.assertions then
            assert_total = assert_total + r.assertions.total
            assert_passed = assert_passed + r.assertions.passed
            passed = r.ok and r.assertions.failed == 0
          elseif r.protocol == "grpc" then
            passed = r.ok and r.status == 0
          else
            passed = r.ok and r.status >= 200 and r.status < 400
          end
          if passed then
            succeeded = succeeded + 1
          end
          total_time = total_time + r.time
        end
        local level = (succeeded == #results) and vim.log.levels.INFO or vim.log.levels.WARN
        local msg = string.format("Nuntio batch: %d/%d succeeded (%s total)", succeeded, #results, Format.format_duration(total_time))
        if assert_total > 0 then
          msg = msg .. string.format(" · assertions: %d/%d passed", assert_passed, assert_total)
        end
        vim.notify(msg, level)
      end
      if on_finished then on_finished(results) end
      return
    end

    local current = queue[idx]
    idx = idx + 1

    M.run_block(current, doc_vars, bufnr, buffer_dir, shared_block, function(success, resp)
      table.insert(results, {
        name = current.name or current.url,
        protocol = (resp and resp.protocol) or current.protocol or "http",
        method = current.method,
        status = resp and resp.status or 0,
        time = resp and resp.time or 0,
        ok = success,
        assertions = resp and resp.assertions,
      })

      if not success then
        vim.notify("Nuntio: stopped run queue on error.", vim.log.levels.WARN)
        if on_finished then on_finished(results) end
        return
      end
      vim.schedule(step)
    end, all_blocks or queue)
  end

  step()
end

return M
