-- Mission file probe: one case per request. `run.sh` fills the placeholders
-- and runs this with `cargo xtask eval <server> hook`.
--
-- The files are under <profile>/nanoprobe/dev/missions/, where
-- `cargo xtask load` puts them. `variants.py` makes them: the same template
-- with only `mission.start_time` changed.
--
-- ACTION:
--   read           the running mission's file, its start_time, the server's
--                  mission list and the profile folder
--   load           net.load_mission(NAME); wait for onSimulationStart and read
--                  the file and start_time DCS then reports
--   write-inplace  open NAME for writing in place and write SRC's bytes into
--                  it, while NAME may be the running mission
--   write-rename   write SRC's bytes to NAME.tmp, remove NAME, and rename
--                  NAME.tmp to NAME
--   stop           read the players and the running file, then net.stop_game()
--   list-append    net.missionlist_append(NAME)
--   list-delete    net.missionlist_delete(INDEX)
-- Rule: recorded as read; the results document sets the pass rule per case.
-- states: hook
-- timeout: 600

local E = ...
local ACTION = '<action>'
local NAME = '<name>'
local SRC = '<src>'
local INDEX = tonumber('<index>')

local sep = lfs.writedir():find('\\', 1, true) and '\\' or '/'
local dir = lfs.writedir() .. 'nanoprobe' .. sep .. 'dev' .. sep .. 'missions' .. sep

-- The start time two ways: the hook's DCS.getCurrentMission, and env.mission
-- in the server state.
local function start_time()
  local hook
  local ok, mission = pcall(DCS.getCurrentMission)
  if ok and type(mission) == 'table' and type(mission.mission) == 'table' then
    hook = mission.mission.start_time
  end
  local env = E.pack(E.cross('server', 'return env and env.mission and env.mission.start_time'))
  return { hook = hook, env = env }
end

local function read_file(path)
  local f, err = io.open(path, 'rb')
  if not f then
    return nil, err
  end
  local data = f:read('*a')
  f:close()
  return data
end

local function list()
  return E.pack(pcall(net.missionlist_get))
end

if ACTION == 'read' then
  E.observe('mission_file', DCS.getMissionFilename(), { info = true })
  E.observe('start_time', start_time(), { info = true })
  E.observe('missionlist_get', list(), { info = true })
  E.observe('writedir', lfs.writedir(), { info = true })
  return true
end

if ACTION == 'load' then
  local path = dir .. NAME
  local seq = E.hook.seq()
  E.observe('load_returns', E.pack(pcall(net.load_mission, path)), { info = true })
  return E.wait(function()
    local started
    for _, entry in ipairs(E.hook.since(seq)) do
      started = started or entry.name == 'onSimulationStart'
    end
    if not started then
      return nil
    end
    E.observe('mission_file', DCS.getMissionFilename(), { info = true })
    E.observe('start_time', start_time(), { info = true })
    return true
  end, 300)
end

if ACTION == 'write-inplace' or ACTION == 'write-rename' then
  local data, err = read_file(dir .. SRC)
  if not data then
    error('cannot read ' .. SRC .. ': ' .. tostring(err))
  end
  E.observe('running_file', DCS.getMissionFilename(), { info = true })
  local target = dir .. NAME
  if ACTION == 'write-inplace' then
    local f, open_err = io.open(target, 'wb')
    E.observe('open_for_write', { ok = f ~= nil, err = open_err }, { info = true })
    if f then
      -- A hook state's file write returns nil on success (LIVE, lua/mock/dcs.lua).
      E.observe('write', E.pack(pcall(f.write, f, data)), { info = true })
      E.observe('close', E.pack(pcall(f.close, f)), { info = true })
    end
  else
    local tmp = target .. '.tmp'
    local f, open_err = io.open(tmp, 'wb')
    if not f then
      error('cannot write ' .. tmp .. ': ' .. tostring(open_err))
    end
    f:write(data)
    f:close()
    E.observe('remove', E.pack(os.remove(target)), { info = true })
    E.observe('rename', E.pack(os.rename(tmp, target)), { info = true })
    os.remove(tmp)
  end
  local now = read_file(target)
  E.observe('target_matches_src', now == data, { info = true })
  return true
end

if ACTION == 'stop' then
  E.observe('players', E.pack(pcall(net.get_player_list)), { info = true })
  E.observe('running_file', DCS.getMissionFilename(), { info = true })
  E.observe('stop_returns', E.pack(pcall(net.stop_game)), { info = true })
  return true
end

if ACTION == 'list-append' then
  E.observe('append_returns', E.pack(pcall(net.missionlist_append, dir .. NAME)), { info = true })
  E.observe('missionlist_get', list(), { info = true })
  return true
end

if ACTION == 'list-delete' then
  if not INDEX then
    error('no index')
  end
  E.observe('delete_returns', E.pack(pcall(net.missionlist_delete, INDEX)), { info = true })
  E.observe('missionlist_get', list(), { info = true })
  return true
end

error('unknown action ' .. ACTION)
