local M = {}

local MEDIA_TYPE = "text/event-stream"

local function media_type(value)
  return (value or ""):lower():match("^%s*([^;%s]+)")
end

function M.requested(headers)
  for name, value in pairs(headers or {}) do
    if name:lower() == "accept" then
      for range in value:gmatch("[^,]+") do
        local quality = tonumber(range:lower():match(";%s*q%s*=%s*([%d.]+)"))
        if media_type(range) == MEDIA_TYPE and quality ~= 0 then return true end
      end
    end
  end
  return false
end

function M.is_response(status, headers)
  return status >= 200 and status < 300 and media_type(headers["content-type"]) == MEDIA_TYPE
end

--- Capture a streaming body without retaining an unbounded response in memory.
function M.new(limit)
  local chunks = {}
  local body = ""
  local size = 0

  return {
    push = function(chunk)
      chunks[#chunks + 1] = chunk
      size = size + #chunk
    end,

    --- Return the captured body and its original size. A non-SSE response keeps all bytes.
    read = function(is_event_stream)
      if #chunks > 0 then
        body = body .. table.concat(chunks)
        chunks = {}
        if is_event_stream and #body > limit then
          -- Drop any leading UTF-8 continuation bytes left by the cut.
          body = body:sub(-limit):gsub("^[\128-\191]+", "")
        end
      end
      return body, size
    end,
  }
end

return M
