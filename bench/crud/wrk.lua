-- wrk requests for one scenario of run.py, and the result as one JSON line.
-- Usage: wrk ... -s wrk.lua URL -- SCENARIO SEED
local ROWS = 10000
local json = { ["Content-Type"] = "application/json" }
local fields = '{"name":"item %d","description":"Description of item %d, long enough to look like a real one.",'
  .. '"price_cents":%d,"quantity":%d}'

local function item(n)
  return string.format(fields, n, n, n * 100, n % 50)
end

local scenarios = {
  health = function() return wrk.format("GET", "/health") end,
  get = function() return wrk.format("GET", "/items/" .. math.random(ROWS)) end,
  list = function() return wrk.format("GET", "/items?limit=20&after=" .. math.random(0, ROWS - 20)) end,
  update = function()
    local n = math.random(ROWS)
    return wrk.format("PUT", "/items/" .. n, json, item(n))
  end,
  create = function() return wrk.format("POST", "/items", json, item(math.random(ROWS))) end,
}

function init(args)
  request = scenarios[args[1]]
  math.randomseed(tonumber(args[2]))
end

function done(summary, latency)
  local e = summary.errors
  io.write(string.format(
    'RESULT {"requests":%d,"seconds":%.6f,"bytes":%d,"p50_us":%d,"p90_us":%d,"p99_us":%d,"max_us":%d,'
      .. '"bad_status":%d,"socket_errors":%d}\n',
    summary.requests, summary.duration / 1e6, summary.bytes,
    latency:percentile(50), latency:percentile(90), latency:percentile(99), latency.max,
    e.status, e.connect + e.read + e.write + e.timeout))
end
