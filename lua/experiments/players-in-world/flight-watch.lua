-- Players in the world: what DCS itself reports for the units of the live
-- test, independent of the agent. Installs (or, run again, reads and clears)
-- a recorder in the mission scripting environment (`sse` state):
--
-- - every world event whose initiator or target is a watched unit: its id,
--   its `time`, the unit's name, and `inAir()` and `isExist()` read in the
--   handler;
-- - for S_EVENT_PLAYER_LEAVE_UNIT (21), whether the unit still exists and
--   is in the air in the handler, and at the first and second timer tick
--   after it (`timer.scheduleFunction` at `time + 0.001`, which DCS runs at
--   its next simulation frame: UNVERIFIED, recorded with the time it ran);
-- - every 0.5 s of model time, `inAir()` of each watched unit that exists,
--   kept only when it changes.
--
-- Watched units are those whose unit name is in WATCH, or starts with an
-- entry that ends in `*`. ACTION is `install`, `read` (returns the log so far and keeps it) or
-- `stop` (returns the log and removes the recorder). The touch-and-go
-- handler: with TOUCH_GROUP set at install, the first S_EVENT_RUNWAY_TOUCH
-- (55) or S_EVENT_LAND (4) of that group's unit gives the group TOUCH_ROUTE
-- at once, so the aircraft is told to fly on while it rolls.
-- states: sse
-- timeout: 30

local E = ...
local ACTION = '<action>'
local WATCH = {--[[names]]}
local TOUCH_GROUP = '<touch_group>'
local TOUCH_ROUTE = {--[[touch_route]]}

local R = rawget(_G, 'np_flight_watch')

if ACTION ~= 'install' then
  if not R then
    return { installed = false }
  end
  local out = { installed = true, log = R.log, dropped = R.dropped, touch = R.touch }
  if ACTION == 'stop' then
    world.removeEventHandler(R.handler)
    R.stopped = true
    _G.np_flight_watch = nil
  end
  return out
end

if R then
  world.removeEventHandler(R.handler)
  R.stopped = true
end

R = { log = {}, dropped = 0, last = {}, touch = false, stopped = false, frame = 0 }
-- A plain global would land in this request's own environment; the
-- tracked one is the state's, and a reset removes it.
E.track.global('np_flight_watch', R)
local LIMIT = 4000

local function add(entry)
  if #R.log >= LIMIT then
    R.dropped = R.dropped + 1
    return
  end
  entry.t = timer.getTime()
  entry.frame = R.frame
  R.log[#R.log + 1] = entry
end

local function watched(name)
  if type(name) ~= 'string' then
    return false
  end
  for _, w in ipairs(WATCH) do
    if name == w or (w:sub(-1) == '*' and name:sub(1, #w - 1) == w:sub(1, -2)) then
      return true
    end
  end
  return false
end

local function read(obj)
  local ok, name = pcall(function() return obj:getName() end)
  if not ok then
    return nil
  end
  local exist = select(2, pcall(function() return obj:isExist() end))
  local air = select(2, pcall(function() return obj:inAir() end))
  return name, exist, air
end

local function after_leave(name, n)
  return function(_, time)
    if R.stopped then
      return nil
    end
    local u = Unit.getByName(name)
    local air, exist = nil, nil
    if u then
      air = select(2, pcall(function() return u:inAir() end))
      exist = select(2, pcall(function() return u:isExist() end))
    end
    add({ kind = 'after_leave', tick = n, unit = name, found = u ~= nil, exists = exist, in_air = air, scheduled = time })
    if n < 2 then
      timer.scheduleFunction(after_leave(name, n + 1), nil, timer.getTime() + 0.001)
    end
    return nil
  end
end

R.handler = {}
function R.handler:onEvent(e)
  if R.stopped or type(e) ~= 'table' then
    return
  end
  local entry
  for _, side in ipairs({ 'initiator', 'target' }) do
    local obj = e[side]
    if type(obj) == 'table' then
      local name, exist, air = read(obj)
      if watched(name) then
        entry = entry or { kind = 'event', id = e.id, time = e.time }
        entry[side] = { name = name, exists = exist, in_air = air }
      end
    end
  end
  if not entry then
    return
  end
  if e.place and type(e.place) == 'table' then
    entry.place = select(2, pcall(function() return e.place:getName() end))
  end
  add(entry)
  if e.id == world.event.S_EVENT_PLAYER_LEAVE_UNIT and entry.initiator then
    timer.scheduleFunction(after_leave(entry.initiator.name, 1), nil, timer.getTime() + 0.001)
  end
  if TOUCH_GROUP ~= '' and not R.touch and entry.initiator
    and (e.id == world.event.S_EVENT_RUNWAY_TOUCH or e.id == world.event.S_EVENT_LAND) then
    local g = Group.getByName(TOUCH_GROUP)
    local u = g and g:getUnit(1)
    if u and u:getName() == entry.initiator.name then
      R.touch = true
      local ok, err = pcall(function()
        g:getController():setTask({ id = 'Mission', params = { route = { points = TOUCH_ROUTE } } })
      end)
      add({ kind = 'touch_route', ok = ok, err = (not ok) and tostring(err) or nil, on = e.id })
    end
  end
end
world.addEventHandler(R.handler)

local function poll(_, time)
  if R.stopped then
    return nil
  end
  for _, coa in ipairs({ coalition.side.RED, coalition.side.BLUE, coalition.side.NEUTRAL }) do
    for _, cat in ipairs({ Group.Category.AIRPLANE, Group.Category.HELICOPTER }) do
      for _, g in ipairs(coalition.getGroups(coa, cat) or {}) do
        for _, u in ipairs(g:getUnits() or {}) do
          local name, _, air = read(u)
          if watched(name) and R.last[name] ~= air then
            R.last[name] = air
            local p = u:getPoint()
            local v = u:getVelocity()
            add({
              kind = 'in_air', unit = name, in_air = air,
              agl = p.y - land.getHeight({ x = p.x, y = p.z }),
              speed = math.sqrt(v.x * v.x + v.y * v.y + v.z * v.z),
            })
          end
        end
      end
    end
  end
  return time + 0.5
end
timer.scheduleFunction(poll, nil, timer.getTime() + 0.5)

-- A frame counter: a function due 1 ms on runs once a frame (UNVERIFIED), so
-- each entry's `frame` tells whether two entries came in different frames.
local function count(_, time)
  if R.stopped then
    return nil
  end
  R.frame = R.frame + 1
  return time + 0.001
end
timer.scheduleFunction(count, nil, timer.getTime() + 0.001)

return { installed = true }
