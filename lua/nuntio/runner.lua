local Config = require("nuntio.config")
local Curl = require("nuntio.transport.curl")
local Env = require("nuntio.env")
local Format = require("nuntio.ui.format")
local Inlay = require("nuntio.ui.inlay")
local Processors = require("nuntio.processors")
local Request = require("nuntio.request")
local RequestId = require("nuntio.request_id")
local RequestVars = require("nuntio.parser.request_vars")
local Session = require("nuntio.ui.session")
local Store = require("nuntio.store")
local View = require("nuntio.ui.view")

local M = {}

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
function M.run_block(block, doc_vars, bufnr, buffer_dir, shared_block, on_complete, all_blocks, chain_ctx)
  if block.is_shared and block.url == "" then
    if on_complete then on_complete(true, nil) end
    return
  end

  -- Check and resolve unexecuted dependencies if all_blocks provided
  if all_blocks and Config.get().auto_run_dependencies ~= false then
    local prereqs, err = RequestVars.resolve_dependency_order(block, all_blocks, buffer_dir)
    if err then
      vim.notify("Nuntio: " .. err, vim.log.levels.WARN)
    elseif prereqs and #prereqs > 0 then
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
          M.run_block(block, doc_vars, bufnr, buffer_dir, shared_block, on_complete, nil, target_chain_ctx)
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
          if not success or (resp and resp.status >= 400) then
            vim.notify(string.format("Nuntio: prerequisite '%s' failed (status %s). Aborted chain.", p_block.name or "prereq", tostring(resp and resp.status or "err")), vim.log.levels.ERROR)
            if on_complete then on_complete(false, nil) end
            return
          end

          -- Record exported variables
          local exported = {}
          if p_block.name then
            local refs = RequestVars.get_block_variable_references(block, all_blocks, buffer_dir)
            local expr_list = refs[p_block.name] or {}
            for _, expr in ipairs(expr_list) do
              local val = RequestVars.resolve(expr)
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
            method = p_block.method or "GET",
            url = p_block.url or "",
            status = resp and resp.status or 0,
            status_text = resp and resp.status_text or "",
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
        end, nil, p_chain_ctx)
      end

      run_prereq_step(1)
      return
    end
  elseif Config.get().auto_run_dependencies == false then
    local deps = RequestVars.get_block_dependencies(block, buffer_dir)
    for _, d in ipairs(deps) do
      if not Store.get_by_name(d) and not Store.get_request_by_name(d) then
        vim.notify(string.format("Nuntio: warning: referenced request '%s' has not been executed yet.", d), vim.log.levels.WARN)
      end
    end
  end

  handle_prompts(block)

  local resolved = Request.resolve(block, doc_vars, buffer_dir, bufnr, shared_block)
  local status_line = resolve_status_line(bufnr, block, resolved.icon_line)
  local request_ref = RequestId.from_block(block, bufnr, all_blocks, resolved.url)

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

  Curl.execute(resolved, function(raw_res, err)
    Session.on_request_finished()

    if err or not raw_res then
      Inlay.set_error(bufnr, status_line, err or "Request failed")
      vim.notify(string.format("Nuntio error: %s", err or "unknown error"), vim.log.levels.ERROR)
      if on_complete then on_complete(false, nil) end
      return
    end

    -- Build StoredResponse
    local decoded_json = nil
    if raw_res.body and raw_res.body ~= "" then
      local ok, j = pcall(vim.json.decode, raw_res.body)
      if ok and type(j) == "table" then
        decoded_json = j
      end
    end

    local request_snapshot = {
      method = resolved.method,
      url = resolved.url,
      headers = vim.deepcopy(resolved.headers or {}),
      body = resolved.body or "",
    }

    ---@type NuntioStoredResponse
    local stored = {
      id = Store.next_id(),
      name = resolved.name,
      method = resolved.method,
      url = resolved.url,
      status = raw_res.status,
      status_text = raw_res.status_text,
      http_version = raw_res.http_version,
      headers = raw_res.headers,
      raw_headers = raw_res.raw_headers,
      cookies = raw_res.cookies,
      body = raw_res.body,
      raw_body = raw_res.body,
      json = decoded_json,
      time = raw_res.duration_ms,
      stats = raw_res.stats,
      verbose = raw_res.verbose,
      timestamp = os.time(),
      env = Env.get_current_env(bufnr),
      request_ref = request_ref,
      request_snapshot = request_snapshot,
    }

    -- Record chain metadata if this execution was part of an auto-run chain
    if chain_ctx then
      local injected = {}
      if chain_ctx.step == chain_ctx.total then
        local refs = RequestVars.get_block_variable_references(block, all_blocks, buffer_dir)
        for _, expr_list in pairs(refs) do
          for _, expr in ipairs(expr_list) do
            local val = RequestVars.resolve(expr)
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
          method = resolved.method,
          url = resolved.url,
          status = raw_res.status,
          status_text = raw_res.status_text,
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
        local up_resp = Store.get_by_name(dep_name)
        if up_resp then
          local exported = {}
          for _, expr in ipairs(expr_list) do
            local val = RequestVars.resolve(expr)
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
            method = up_resp.method,
            url = up_resp.url,
            status = up_resp.status,
            status_text = up_resp.status_text,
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
          method = resolved.method,
          url = resolved.url,
          status = raw_res.status,
          status_text = raw_res.status_text,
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
          local up_resp = Store.get_by_name(dep_name)
          if up_resp then
            up_resp.chain = stored.chain
          end
        end
      end
    end

    -- Run metadata post-processors (@assert, @jq, @env-json-key, redirect >>)
    Processors.process(resolved, stored)

    -- Update inlay with status, duration & assertion summary
    Inlay.set_done(bufnr, status_line, raw_res.status, raw_res.duration_ms, stored.assertions)

    -- Save in store
    Store.add_response(stored, request_snapshot)
    Session.prune_filters()

    -- Hand off response to UI controller (respects auto_open, focus_on_run, and dismissal)
    View.on_response_received(stored)

    if on_complete then
      on_complete(true, stored)
    end
  end)
end

--- Run queue of multiple blocks sequentially
---@param queue NuntioBlock[]
---@param doc_vars table<string, string>
---@param bufnr integer
---@param buffer_dir string
---@param shared_block? NuntioBlock
---@param on_finished? fun(results?: table[])
function M.run_queue(queue, doc_vars, bufnr, buffer_dir, shared_block, on_finished)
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
    end, queue)
  end

  step()
end

return M
