local M = {}

-- Ranges are zero-based UTF-8 byte offsets, with an exclusive end.
function M.tokenize(text)
  local tokens, pos, limit = {}, 1, 4096
  while pos <= #text do
    if #tokens >= limit then return nil, "limit" end
    local start = pos
    local ch = text:sub(pos, pos)
    local kind
    if ch:match("%s") then
      kind = "space"
      repeat pos = pos + 1 until pos > #text or not text:sub(pos, pos):match("%s")
    elseif ch == "#" then
      kind = "comment"
      pos = (text:find("\n", pos, true) or (#text + 1))
    elseif ch == '"' then
      kind = "string"
      pos = pos + 1
      local closed = false
      while pos <= #text do
        local c = text:sub(pos, pos)
        if c == "\\" then
          pos = pos + 2
        elseif c == '"' then
          pos = pos + 1
          closed = true
          break
        else
          pos = pos + 1
        end
      end
      pos = math.min(pos, #text + 1)
      if not closed then kind = "unfinished_string" end
    elseif ch:match("[%a_]") or ch:byte() >= 128 then
      kind = "identifier"
      repeat
        pos = pos + 1
        local c = text:sub(pos, pos)
        if c == "" or not (c:match("[%w_]") or c:byte() >= 128) then break end
      until false
    elseif ch:match("%d") then
      kind = "number"
      pos = pos + 1
      while pos <= #text and text:sub(pos, pos):match("[%d%.eE]") do pos = pos + 1 end
    else
      kind = "symbol"
      local pair = text:sub(pos, pos + 1)
      if pair == "|=" or pair == "==" or pair == "!=" or pair == ">=" or pair == "<="
        or pair == "//" or pair == "+=" or pair == "-=" or pair == "*=" or pair == "/="
      then
        pos = pos + 2
      else
        pos = pos + 1
      end
    end
    tokens[#tokens + 1] = {
      kind = kind, text = text:sub(start, pos - 1), start = start - 1, finish = pos - 1,
    }
  end
  return tokens
end

-- This only identifies clearly unfinished editing states; jq validates complete input.
function M.incomplete(text)
  local tokens = M.tokenize(text)
  if not tokens then return false end
  local stack, last = {}, nil
  local open = { ["("] = ")", ["["] = "]", ["{"] = "}" }
  local close = { [")"] = true, ["]"] = true, ["}"] = true }
  for _, token in ipairs(tokens) do
    local s = token.text
    if token.kind == "unfinished_string" then return true end
    if token.kind ~= "space" and token.kind ~= "comment" then
      last = s
      if open[s] then stack[#stack + 1] = open[s]
      elseif close[s] then
        if stack[#stack] ~= s then return false end
        stack[#stack] = nil
      end
    end
  end
  return #stack > 0 or last == "|" or last == "|=" or last == "=" or last == ":"
end

return M
