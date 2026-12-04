-- Follow-up 3 of ADR 0057: does an airdrome's `Airbase:getID()` equal its key
-- in the running mission's `warehouses.airports`, the number the play copy
-- build writes `dynamicSpawn` under? Read in the server state: every
-- airbase's name, `getID()`, category, and listed aircraft kinds, and every
-- key of `env.warehouses.airports` with its aircraft flags.
-- Rule: recorded as read. The IDs match when every warehouse airport key is
-- the `getID()` of exactly one airdrome (category 0).
-- states: server
-- timeout: 30

local bases = {}
for _, b in ipairs(world.getAirbases()) do
  local ok_id, id = pcall(b.getID, b)
  local ok_n, name = pcall(b.getName, b)
  local ok_d, desc = pcall(b.getDesc, b)
  local kinds = -1
  local ok_w, wh = pcall(b.getWarehouse, b)
  if ok_w and wh then
    local ok_i, inv = pcall(wh.getInventory, wh)
    if ok_i and type(inv) == 'table' then
      kinds = 0
      for _ in pairs(inv.aircraft or {}) do
        kinds = kinds + 1
      end
    end
  end
  bases[#bases + 1] = {
    id = ok_id and tonumber(id) or tostring(id),
    name = ok_n and name or nil,
    category = ok_d and type(desc) == 'table' and desc.category or nil,
    aircraft_kinds = kinds,
  }
end

local airports = {}
local wh = rawget(env, 'warehouses')
local source = 'env.warehouses'
if type(wh) ~= 'table' then
  source = 'none'
end
if type(wh) == 'table' and type(wh.airports) == 'table' then
  for k, a in pairs(wh.airports) do
    local n = 0
    for _ in pairs(type(a.aircrafts) == 'table' and a.aircrafts or {}) do
      n = n + 1
    end
    airports[#airports + 1] = {
      key = tonumber(k) or tostring(k),
      dynamic_spawn = a.dynamicSpawn,
      unlimited_aircraft = a.unlimitedAircrafts,
      listed_aircraft_groups = n,
    }
  end
end

-- The match: each warehouse key against the airdromes' IDs.
local by_id = {}
for _, b in ipairs(bases) do
  if b.category == 0 and type(b.id) == 'number' then
    by_id[b.id] = (by_id[b.id] or 0) + 1
  end
end
local unmatched, matched = {}, 0
for _, a in ipairs(airports) do
  if by_id[a.key] == 1 then
    matched = matched + 1
  else
    unmatched[#unmatched + 1] = a.key
  end
end
return {
  theatre = env.mission and env.mission.theatre,
  warehouses_source = source,
  airbases = bases,
  airports = airports,
  matched = matched,
  unmatched = unmatched,
}
