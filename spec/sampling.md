# Sampling

How the agent reads the world inside DCS: the frame's time slice, the tiers that share
it, the full enumeration, and what it reports. The records it writes are in
spec/records.md; the object table's rules are in spec/records.md, "The object table".

## The frame

On every `onSimulationFrame` the hook calls the agent's `frame` with DCS's real time,
model time, pause state, and `DCS.getUnitPositionByObjectId` when the hook's state has
it. `frame` does the link's work and the commands, sweeps the positions it owes with
that getter ("The sweep"), and says whether to pump. When it says so, the hook makes one
`net.dostring_in` call into the shim's `pump` in the `server` state, then calls the
agent's `finish`, which publishes the frame's batch and stores the status block. On any
other frame `frame` does that itself and the hook makes one call.

A sampling frame is one where:

- it is not the frame that makes the agent's system calls (spec/transport.md,
  "Handshake");
- a sidecar is attached and the agent has written its `HELLO`;
- the lifecycle state is `running` or `paused`. Sampling goes on while paused, because
  a restore happens before the resume.

Only a sampling frame sweeps, and only a sampling frame with the shim loaded pumps for
sampling. `frame` also asks for a pump when a command with a `server` handler waits at
the head of the inbound ring (spec/commands.md, "Handlers"). A
detached agent therefore samples nothing and enumerates nothing. Its event handler
still queues the existence checks that events ask for, but no pump runs them, so no row
leaves the table. The shim keeps at most 4,096 unresolved births; the full enumeration
that starts after the next `HELLO` finds the rest, and checks the rows that left while
the agent was detached.

When the hook's state lacks the getter, `frame` sweeps nothing and the pump reads the
positions on the same schedule ("Tiers").

## Slice

All times are agent time on the sim thread, in microseconds, measured with the agent's
clock (`QueryPerformanceCounter` on Windows).

| Name | Value |
|---|---|
| `I` | Running average of the interval between frames (`frame_interval_us`): each new interval weighs 0.05 |
| `A` | The frame's allowance: `overhead_share` × `I` |
| `C` | System-call cost per second: the agent time of the system-call frames in each second of real time, as a running average over seconds, each new second weighing 0.2 |
| `c` | The per-frame charge for the system-call frames: `C` × `I` / 10⁶ |
| `D` | Debt: agent time spent past the allowances, at most one second's budget (`overhead_share` × 10⁶). Below 0 it is credit: allowance earned on frames that spent less, at most 150 µs. The time that births' and the enumeration's balance pays is not in it ("Tiers") |
| `r` | The repayment planned this frame: the smaller of `D` and `A` / 2, when `D` is above 0 |
| `S` | The frame's slice, `slice_us`: the smaller of `A` − `c` − `r` + credit and the cap. The cap is 250 less an estimate of the frame's finish, closing the last batch and writing its record: `close_us` + the batch tail + 2 × the closing's mean deviation, at least 6 µs. The frame's fixed work `F` comes out of `S` (`G`, `B`), so no frame passes 250 µs, except the first pump before a call is measured, a pump under the floor's clamp (`G`), a lone row ("Batches in the pump"), a tier's first batch before its cost is measured, which plans its rows on a guess, and a births or enumeration step dearer than a quarter of the cap inside a planned batch, a single DCS call the clock cannot split (`maintenance_overrun_us`). Host runs count the first pump, the clamp, a tier's unmeasured first batch and a dear enumeration step apart; lone rows and dear births steps stay among their frames over 250 µs. A live report counts `clamped_pumps` and `lone_rows` ("Reporting"). At the default `overhead_share` of 0.003, with `C` at 165 µs a second (one system-call frame a second at its p99, LIVE, docs/results/2026-11-13-e25-cpu-idle.md), no debt and the cap at its largest, 244 µs, the cap binds below about 30 frames a second with full credit (`A` − `c` ≥ 94 µs) and below about 12 with no credit (`A` − `c` ≥ 244 µs). After a frame interval over 2 × `I`, such as a stall, the frame takes no credit |
| `F` | Fixed work: agent time from the start of `frame` to the point of the decision, plus the agent time of the events handled since the last frame, less commanded work done so far (spec/commands.md, "Handlers"). For the pump it includes the frame's sweep |
| `m` | The share of the allowance for births and the enumeration: 0.5, and 0.75 while an enumeration has run longer than `enumeration_s` |
| `R` | The sweep's savings that the pump leaves alone ("The sweep"), `k` times what the sweep has saved. 0 when the pump reads the positions |
| `x` | The running estimate of the cross-state call: the time from `frame`'s decision to the start of the shim's pump, each new call weighing 0.1, one call counting at most 62.5 µs. It decays by 1 % on each pump, and on a frame where 3 × `x` is above `reach` (`G`) and the pump has work worth the call ("The pump's worth"), at most once a frame, so an estimate that is too high cannot keep the pump shut |
| `f` | The running estimate of a pump batch's fixed part ("Tiers"), from the row tiers' batches; until they have one, the fixed part of births' and the enumeration's batches without their first steps (`f_p`). Every tier's batches plan with it. The row tiers' estimate decays by 1 % on each pump that planned a row batch, except a pump whose batch measured it; `f_m` and `f_p` do not decay |
| `G` | The gate: 3 × (`x` + the row tiers' estimate of `f`, 0 until they learn it), but at most `reach` = 0.8 × (min(`A` − `c` + 150, the cap of `S`) − `F` − `R`) and never under 3 × `x`. On every frame, after this frame's decay of `x`, `G` is never under the floor min(`N` + `r_s`, 0.8 × `T`). `r_s` is the subscribed tier's measured row cost when the pump's first batch is the subscribed rows read with their attitude, at a scale of 1, and `T` ≥ the cap of `S` − that cost; otherwise, and while the row is unmeasured, 0. The first batch is theirs when they want a pump and neither births nor the enumeration take a batch, by the planner's own test on the budget the pump would have: what the frame leaves less the larger of `x̄` and `x`, the room for closing (`close_us`, the batch tail, 2 × the closing's mean deviation) and the sweep's savings. The state can still move between the gate and the plan (the credit the pump accrues as it begins, a call slower than its estimate while in debt); such a first batch takes its one row as a lone row. `N`, what a pump needs, is `x̄` + the larger of `f` and `f_m` + `close_us` + 2 × the closing's mean deviation, where `x̄` is the measured call (`xcall_seen_us`, "Reporting"), which does not decay between pumps; it is 0 before the first pump. `T` is the most a frame can have, min(`A` − `c` + 150, the cap of `S`) |
| `B` | The pump's sampling budget: (`S` − `F` − `R`) × `k`. Nothing is sampled when it is 0 or less. `k` is 1, except in a build with fault injection, where the `sampling` fault sets it (spec/faults.md) |

A frame calls the shim's pump only when the pump has work worth the call ("The pump's
worth") and `S` − `F` − `R` is at least `G`. Where `A` − `c` + 150 is within the cap of
`S`, the call and one batch's fixed part then take at most a third of what the frame has
left, as far as credit can reach. Where the cap binds, the gate asks for at most `reach`
or the floor, so they may take more than a third. `reach` counts credit only up to the
cap of `S` and leaves out the sweep's reserve `R`. With full credit, `S` at its cap and
`F` + `R` at most the cap, `S` − `F` − `R` is at least `reach`, so the gate opens once
3 × `x` is at most `reach` and the frame leaves the floor. Where the cap binds with a
large `F` or `R`, `reach` is small: `x` decays below the call's measured cost, and each
pump measures it again. The floor keeps the decayed `x` from opening a pump on a frame
that cannot pay one measured call, a batch's fixed part and its close, so the pump does
not carry the frame past 250 µs. The first pump comes before any call is measured, with
no floor, and may pass 250 µs. `N` holds no row: the frame's first batch takes one row
when it does not fit ("Batches in the pump"), and a floor holding the cheapest owed row
changed no overrun and made urgent checks wait longer. The one exception is `r_s`: a pump
for the subscribed rows read with their attitude comes about twenty times a second, its
first batch is those rows (the planner's order: births, the enumeration, then the
subscribed rows), and where `T` reaches within one such row of the cap, that forced row
carried frames 2 to 6 µs past 250 µs (host survey, share 0.05: 3.1 % of frames). Where `T`
is further below the cap, as at the default share above about 46 frames a second
(`A` − `c` < the cap of `S` − `r_s` − 150, with a 32 µs subscribed row, `C` at 165 µs a
second and the cap at 244 µs), the row cannot pass 250 µs and `r_s` is 0; at
lower frame rates the floor holds it, though in host normal play at the default share the
gate's own term stays above `N` + `r_s` and the row decides no gate (host tests
`a_pump_for_attitude_rows_holds_its_forced_row_in_the_floor`,
`at_the_default_share_the_floor_holds_no_forced_row`,
`at_30_frames_a_second_the_default_share_holds_the_row_as_main_plays`).

When the gate shuts for lack of room (the pump is worth its call and `S` − `F` − `R` is
under `G`) while births, the enumeration, subscribed rows with attitude or an urgent
existence check wait for a pump, the next frame's sweep holds min(max(`N` / 0.8, `N` +
`r_s`), `T`) of the frame for the pump ("The sweep"), with the `r_s` of the floor that
shut the gate. A frame with full credit then leaves the pump at least the floor, so a pump
that waits never waits for good. Where `N` + `r_s` passes 0.8 × `T`, a host
too slow for one measured call and batch in 0.8 of a frame, the floor stops at 0.8 × `T`:
the pump runs, may pass its slice, and is counted in `clamped_pumps` ("Reporting"). Under
Wine the
call costs 22–30 µs (PRIOR, S10, docs/results/2026-11-13-s10-sampling.md) against an
allowance of about 27 µs at 110 frames a second, so frames carry their allowance
forward as credit until a sweep or a pump spends it.

At the end of a frame that is not a system-call frame, the agent takes the frame's
agent time `T` (from the start of `frame` to its end, or to the end of `finish`, plus
the events since the last frame, less commanded work: the span of each command handler
from take to done, and the whole of a pump asked for only for commands, spec/commands.md
"Handlers") and sets `D` to `D` + `T` + `W` − `P` − (`A` − `c` − `E`), held
between −150 µs and its cap. `W` is what the scale `k` withheld from the frame: of the
pump's budget, (`S` − `F` − `R`) × (1 − `k`), and of the sweep's, the cost of the rows
`k` kept it from reading. It counts as spent, so it never returns as credit. `P` is the
time the births' and the enumeration's balance paid on the frame: their batches and, at
`k` = 1, the call and the closes of a pump that read only births or the enumeration and
made no existence checks, less commanded work in that call. `E` is what the balance earned
on the frame ("Tiers"): they keep an account of their own, so their
steps leave no debt for the row tiers to repay. A frame that spends less than its
allowance repays debt or earns credit; one that spends more adds to the debt.

A system-call frame samples nothing, earns no credit and leaves `D` alone. Its time goes
into `C`, so the frames after it repay it a little each, about 1.5 µs of a 27 µs slice
at the server's 110 frames a second with 165 µs a second, one system-call frame a second
at its p99 (LIVE, docs/results/2026-11-13-e25-cpu-idle.md). No frame is skipped to repay it. The cap on
`D` covers a handshake, which brings up to ten system-call frames in a second.

The total agent time therefore differs from `overhead_share` × real time by at most the
debt the cap forgave, the time the births' and the enumeration's balance forgave
(`maintenance_forgiven_us`), and that balance, which lies between 250 µs and
−`L` and repays itself when below 0 ("Tiers"). The mean that
`overhead_share` bounds is measured from real agent time, the `share` the `sampling` LOG
reports, never from the balance or `D`: forgiving time changes only when births, the
enumeration and the row tiers get their turn. No frame's slice is more than 250 µs, and
with credit at most 150 µs a frame at the server's frame rate stays under 250 µs with its
sweep, its pump, the closing and `finish`.

## Tiers

Each tier keeps a cursor over the table and a credit: the rows it is owed. Every
sampling frame each tier's credit grows by the rows one of its sweeps reads times the
real time since the last frame over its target period.

The cap is one sweep's rows for every tier except vitals. The cap of vitals is every
row once, a full slow cycle, `max(n, rows)`, with `n` one sweep's rows and `rows` the
rows in the table. A stall or a hold
by a higher tier can take more than one sweep from vitals, a twelfth of its cycle, and
vitals repays it. Until it is repaid, vitals reads above its rate, with
warehouses behind it, apart from the starvation guard's one row.

The budget goes to the tiers in this order; each takes the rows its credit allows, and
what is left goes on:

| Order | Tier | Rows | Target period | Calls |
|---|---|---|---|---|
| 1 | Births | births waiting to be resolved | each pump | `isExist`, `getName`, `getTypeName`, `getGroup`, `getID`, `getCoalition`, `getCountry`, `getDesc().category`, `getLife0`, `Object.getCategory` for a static, and `getPoint` for one that cannot move |
| 2 | Enumeration, while one runs | every group and static in DCS, and every FARP static a `STATIC_SPAWN` made in this generation | `enumeration_s` | `coalition.getGroups`, `Group.getUnits`, `coalition.getStaticObjects`; `isExist` on a spawned FARP's object; the calls of a birth for an object the table lacks; `getPoint` for a static that cannot move |
| 3 | Subscribed positions | the rows `SUBSCRIBE` names | its `period_s` | as for positions, and `getPosition` when it asks for attitude |
| 4 | Positions | every unit, and every static that can move | `position_s`; five times it for a row that has not moved | `DCS.getUnitPositionByObjectId` |
| 5 | Attitude when stopped | units that stopped since their last attitude | each pump | `getPosition` |
| 6 | Vitals | every row | `vitals_s` for a row `SUBSCRIBE` names; twelve times it for any other row, the slow sweep | `getLife`; `inAir` on a unit row that wants its flight state (below); `isExist` on each row the slow sweep visits |
| 7 | Warehouses and airbases | every airbase of the mission, and of a FARP `STATIC_SPAWN` made in this generation | `warehouse_s` | `getCoalition`, `getWarehouse():getInventory()`; for an airbase a FARP static makes, `isExist` first: on its object for a FARP a `STATIC_SPAWN` made, on the static `StaticObject.getByName` finds with the airbase's ID for a mission FARP |

The shim reads the mission's airbases when a generation starts, and marks each one a
static of the same name and ID makes: a mission FARP. It adds the airbase of a FARP
static when its `STATIC_SPAWN` applies: the object the command's call returns
(`coalition.addGroup` for a live heliport and a heliport group's ruin,
`coalition.addStaticObject` for a single heliport's ruin),
when `Object.getCategory` of it is 4, which is the airbase (spec/world.md, "Kinds"). It
does not look the airbase up by name: a FARP of the name that DCS has not yet removed may
still answer. A FARP spawned again under
the name takes over its entry. When a FARP's static no longer exists, mission FARP or
spawned, or a static of the name that is no FARP replaces a spawned one, the entry stays
as a tombstone, so the airbases after it keep their index; the agent writes no record
for it. Each `getCoalition` is under `pcall`; an airbase whose `getCoalition` raises
writes no record in that pass, since coalition 0 would read as a capture. A FARP a
command destroyed exists in DCS until the simulation next runs (LIVE,
docs/results/2026-11-25-farp-fixes.md): on a paused server its entry turns into a tombstone only
then, when `isExist` reads false.

A FARP static is an object of class `Airbase`, `Object.getCategory` 4, that
`coalition.getStaticObjects` does not list; its birth event has category 4, which the
shim does not queue (LIVE, docs/results/2026-11-25-farp-fixes.md). The shim reads a FARP it spawns
as a static two other ways. When the FARP's `STATIC_SPAWN` applies, the handler queues the
new object as a static birth, so the next pump adds its row. The enumeration's last step
visits each airbase entry a `STATIC_SPAWN` made in this generation that is not a
tombstone, through the entry's object: an entry whose `isExist` reads false or raises is
skipped, and a pending-destroy ID is ignored as in every step. Each visit is one
enumeration item, on the births' and the enumeration's account. With no spawned FARP the
step makes no DCS call. A FARP the mission file places is not read as a static.

Which rows a sweep reads:

- **Positions.** A unit or a movable static that moves is read on every position sweep.
  One whose position changed by less than 0.5 m on three reads in a row is read once in
  five sweeps; each sweep reads the rows whose slot plus the sweep's count divides by
  five. The first read that finds it moved more than 0.5 m returns it to every sweep,
  so a row that starts to move is seen up to five position periods late, once. A static
  that can move is one whose `Object.getCategory` is 6, cargo; the shim reads that once
  when it adds the row. Whether the getter follows cargo that an aircraft carries is
  UNVERIFIED.
- **A static that cannot move** has no place in the positions tier. The shim reads its
  `getPoint` when it adds the row and each time an enumeration finds it, and the agent
  writes it in a `POSITIONS` record after the `OBJECT` records of that batch.
- **Life.** Those of a row `SUBSCRIBE` names are read on every vitals sweep.
  Any other row's, with no exception for aircraft, are read once in twelve vitals
  sweeps, the slow sweep (60 s at the default `vitals_s`); once when the row is added; and after an
  `S_EVENT_HIT` names the row as its target, no sooner than 1 s after the row's last
  read. The slow sweep also checks `isExist` on each row it visits, which
  finds a kill that sent no hit event (spec/records.md, "The object table"). A sidecar subscribes the units players occupy.
- **Flight state.** A unit row's `inAir` is read in the same batch as its life, right
  after `getLife`, and only when the row wants it: on every vitals read of a subscribed
  row; on the read when the row is added; on the read after its first `OBJECT` after a
  `HELLO`; and on a read that `S_EVENT_TAKEOFF`, `S_EVENT_LAND`,
  `S_EVENT_RUNWAY_TAKEOFF` or `S_EVENT_RUNWAY_TOUCH` asks for when it names the row as
  initiator. Such an event marks the row for one read of its life and flight state, no
  sooner than 1 s after the row's last life read, as a hit does. A read made marks the
  row's flight state read; one whose life read was left out, or whose `inAir` raised,
  leaves it wanted. The `VITALS` row's flags say whether it was read and what it gave
  (spec/records.md, "Layout: VITALS"). A static row never reads it. The vitals tier's
  cost per row covers the read: `inAir` costs about 230 ns (LIVE,
  docs/results/2026-11-11-server-gate.md); with the reads, a vitals row costs 0.6-1.4 µs
  against the 1.3-1.5 µs of the stored baseline, and the mean share holds (LIVE,
  docs/results/2026-12-01-players-in-the-world.md).
- **Ammunition** has no tier and no period. A birth or a takeoff of a unit a player
  occupies asks for one read of that unit's ammunition ("Loadout reads"). No other unit
  is read for ammunition, or asked for a player name.
- An event with no target, and an event naming an object the table
  lacks, marks nothing. Damage that sends no event, such as a scripted explosion's
  splash on a unit it does not kill (LIVE), shows at the row's next slow sweep of life.
- **After a `HELLO`** the agent reads every row again. Every row returns to every
  position sweep until it has again read unmoved three times. Each row that is not read on every
  vitals sweep is marked for one read of its life when its first `OBJECT` after the
  `HELLO` is queued, so the read follows that `OBJECT`. After the first `HELLO` to a
  sidecar of a new boot, and after an agent process's first `HELLO`, a life read of a
  row with no `OBJECT` queued since that `HELLO` is not written and does not count as
  the row's read time; a mark the read used is spent, and the row's `OBJECT` marks it
  again unless a subscription reads it on every vitals sweep (spec/records.md,
  "Samples"). A cursor read left out this way counts in the
  tier's credit and the window's `swept_vitals` as any cursor read does; a marked read
  left out counts in neither, as any marked read.

Rows that an event, an addition or a row's first `OBJECT` after a `HELLO` marked are
read at the start of their tier's next batch, before the cursor's rows, and do not
count against the tier's credit.

When the budget cannot meet every target, the tiers lower in the table get less, so the
rates fall in the order of plan section 4.2: warehouses first, then
vitals, then the positions of rows no subscription names. Subscribed positions fall
last. The enumeration keeps its period, within the limit below.

The rank is strict. A lower tier gets rows only when every tier above it has been paid
what it owes. When the budget cannot pay a higher tier in full, the lower tiers get no
rows at all and their periods grow ("Achieved period"). That happens at a tenth of the
slice, and in the release build when the slice is capped at very low frame rates, when a
subscription saturates the budget, or when `overhead_share` is near its floor. With the
sweep in `frame`, the pump reads no tier below the positions while the sweep owes more
than a quarter of a position period's rows and 64.

**Starvation guard.** At a scale of 1, with the sweep not behind, a tier below the
positions that the pumps could not afford is late and goes right after the subscribed
rows, with one row, ahead of owed vitals. A tier is late only when the budget is at a
scale of 1, the pumps could not afford it (it carries the mark of "The pump's worth") and
the sweep is not behind. The wait is timed
from the tier's last planned batch, or from its first owed row when none was planned.
Warehouses are late when two rows are owed and the wait passed the pump's 1
s wait. Vitals is late when the wait passed 1 vitals period, and takes its rows by the
rank. A late tier takes at most one row per late interval. With the guard on, the vitals
period stays inside the 4.5-6.5 s band of the vitals target as a rate: the target × the
sum of `due_vitals` / the sum of `swept_vitals` ("Reporting") over steady windows of at
least two minutes. One window's rate, like a single reading of the period, can show an
enumeration's wait ("Achieved period"). A warehouse read whose cost is unmeasured plans
one row, and only when what is left of the budget exceeds a batch's fixed part by 62.5 µs;
warehouse rows are still read within about 2 × their period or the pump's 1 s wait.

Births and the enumeration take at most the share `m` of the sampling time, whether or not
a row tier owes rows, from an account of their own. A balance in µs gains `m` × (`A` − `c`
− the frame's fixed work before the sweep) × `k` on every frame that is not a system-call
frame: up to 250 µs while births or an enumeration wait, and only up to 0 while none does,
so that it repays its own deficit. What it gains on a frame leaves that frame's allowance
for the row tiers (`E` in "Slice"). It loses the time of their batches, and that time is
not the row tiers' debt (`P` in "Slice"); at `k` = 1 a pump whose batches were all births
or the enumeration, and that made no existence checks, also pays its call and its closes
from the balance. Their own time is never the row tiers' debt. Below a scale of 1 a batch
also costs the balance the share of a whole batch the scale withholds (below), and that
charge stops at −1,000 µs. Their own time may take the balance below −1,000 µs, down to
−`L`, the larger of the debt's cap, `overhead_share` × 10⁶ µs, and 1,000 µs (−3,000 µs at
0.3 %); past it the time is forgiven and counted (`maintenance_forgiven_us`). A batch
starts only on a balance that pays it (below), so only a step dearer than that balance
plus `L`, a DCS stall inside it, passes the bound. With steps of 687 and 1,140 µs, or of
2,000 µs, the balance forgives nothing; a nonzero value in a live run marks a DCS stall
inside a step, and the live measure reports it with its window. One dear step, such as a
`coalition.getGroups` of 687 or 1,140 µs (PRIOR, S10 and S11), therefore keeps births and
the enumeration out until the balance has earned its time back, at most the bound over
their share of a frame (about 2.5 s at 110 frames a second), and leaves the positions
sweep's slice alone.
While a row tier owes rows they take a batch only when the balance covers one batch: the
smaller of 3 × the measured call and the cost of the rows still owed plus `batch_us`, at
most the most a frame can reach. When no row is owed they take a batch only while the
balance is at or above 0. The plan, the pump's worth (below) and the gate below a scale of
1 apply this one rule, so a pump that comes for births or the enumeration alone comes only
when the balance pays its first batch, and their time stays within `m` of the sampling
time. A batch of births or the enumeration costs the balance the larger of the batch's
time and its batch cost × (1 − `k`), so at a scale below 1 maintenance yields to the
tiers: it falls about as `k`^1.7, to about 2 % of its rate at `k` = 1 when `k` = 0.1 with
rows owed. At `k` = 1 nothing changes. While a tier above the positions or an urgent existence
check waits for a pump, the sweep takes at most 1 − `m` of a frame, so the pump has room
in each frame ("The sweep"). While births or an enumeration wait, the sweep may read unsubscribed positions
while subscribed rows with attitude are owed. The row tiers therefore always keep the
rest of the sampling time, so subscribed positions keep a rate even at a tenth of the
slice, where that takes precedence over the enumeration's period. At live row costs a
subscribed row with attitude costs about as much as the call (28-35 µs against 34-42 µs,
LIVE, docs/results/2026-11-15-sampler-live-costs.md): a tenth of the budget is under two
such rows, each pump reads one by the lone-row rule ("Batches in the pump"), and that
bounds their keep, 0.52 of their rate at `k` = 1 in the host model of those costs
(`at_a_tenth_with_live_attitude_costs_subscribed_rows_keep_the_rank`). They still keep
at least the positions' ratio.

Births go before a running enumeration. The enumeration finds the objects that births
added already in the table; the birth of an object the enumeration already added costs
one `wants` check and is dropped. Every birth resolves within one enumeration period
plus that enumeration's duration. While births wait, as in a fill of 2,000 objects at
37 µs a birth (LIVE, S11), the enumeration waits behind them.

The shim resolves the oldest birth first. A unit's row therefore trails its birth by
the births ahead of it, and never by those born after it. Births resolve at 26 to 34 a
second, about 30, on a server at 96 to 113 frames a second (LIVE,
docs/results/2026-11-17-bind-lag.md). When objects are born faster than that, the last
of `N` born at `s` a second gets its row about `N` × (1 / 30 − 1 / `s`) seconds after
its birth.

The units of a group the platform spawns do not wait for this tier: the `GROUP_SPAWN`
handler reads them and adds their rows as part of the command (spec/commands.md,
"Layout: GROUP_SPAWN"), outside the sampling budget. Their births still arrive; each
costs this tier one `wants` check and is dropped, as the birth of an object the
enumeration added is. The tier's reads are for objects the platform did not spawn with
`GROUP_SPAWN`: a mission's own units as they activate, players' aircraft, statics, and a
unit the handler could not read.

### Loadout reads

The ammunition of a unit a player occupies is read on two events and on no period. The
event handler does not read it. It marks the initiator's object ID with the cause, birth
or takeoff, and only for a unit a player occupies:

- **A birth** (`S_EVENT_BIRTH` whose initiator category, when the event has one, is 1, a
  unit) is marked when a connected player holds the slot the unit was born in: the
  event's `INITIATOR_MISSION_ID` equals the slot ID of a `PLAYER` record, without its
  `_N` seat suffix (spec/records.md, "Codes: event_field"). The agent keeps each
  connection's slot from the `PLAYER` records it writes: every record but a `DISCONNECT`
  carries the slot the player holds now, an empty slot holds none, and it keeps at most
  1,024 connections. A player takes the slot before the unit is born in it (LIVE,
  docs/results/2026-11-17-bind-lag.md: 47 s before, for a client slot). Whether a
  dynamic-spawn slot's ID equals its unit's mission ID is UNVERIFIED; where it does not,
  the birth is not read. A birth that comes before its slot's `PLAYER` record is not
  marked, and neither is that unit's takeoff; the sidecar's join of a player to a unit
  takes either order (spec/world.md, "Seat occupancy"). The server's own connection
  writes no `PLAYER` record (spec/records.md, "Layout: PLAYER"), so it holds no slot
  here: the aircraft of a player who hosts the server from the client has no loadout
  read. The held slots are
  not cleared on a mission load. Whether DCS reports a slot change for each connected
  player then is UNVERIFIED; a slot left held marks the birth of a unit of the next
  mission whose mission ID equals it, which costs that unit one `getPlayerName` call.
- **A takeoff** (`S_EVENT_TAKEOFF`, the same category rule) is marked when the unit's
  birth was marked. The agent keeps those units, at most 1,024, each until its row
  leaves, its birth's mark is dropped with no row, or the mission generation changes. A
  marked birth past the 1,024 is still read; its unit's takeoff is not.

Any other unit gets no mark: the birth or the takeoff of an AI unit costs the pump
nothing, however many are born at once.

A birth's row does not exist yet when the event arrives, so the mark names the object ID
and waits for the row. A second event for a marked object replaces its cause: the later
one is kept. A mark for an object that has a row that is not a unit is not kept; a mark
whose object has no row after 600 pumps is dropped; a removed row loses its mark.

The pump makes the reads after its tiers, so the births it resolved are in the table.
Births come first. While any birth waits for the pump, no mark is handed out and a pump
does not count a mark as work, so the marks never take the pump from the births. A mark's
wait of 600 pumps counts only pumps in which it could have been handed out, those with no
birth pending, so a long spawn does not expire a player's mark. With no birth pending, a
pump takes at most 8 marks, and at most as many as the budget left after the tiers pays
for at the cost of a vitals row each, and at least one; the rest wait for the next pump.
A mark costs more than a vitals row: its `getPlayerName` call and bookkeeping take about
22 µs (LIVE, docs/results/2026-11-17-s19-spawn-state.md, on AI units), and the `getAmmo`
call of a player's unit adds a cost that is UNVERIFIED. Marks come only for players'
units, a few at a time, so the difference is the frame's debt. A pump with no birth
pending and a mark that has its row counts as having work ("The pump's worth"). The list
holds at most 1,024
marks; when it is full, a new mark drops the oldest and the drop is counted. For each
mark the shim calls `Unit.getPlayerName` under `pcall`, in the pump and never in the event
handler. A unit with no player name is dropped with no further read and no record. For a
unit with one, the shim calls `getAmmo`, reduces each row to its type name
(`desc.typeName`) and count, keeps at most 64 rows, and the agent writes one `AMMO` record
with the cause (spec/records.md, "Layout: AMMO"). A read that raises writes nothing and
counts in the shim's read errors.

The cost of a player unit's birth or takeoff is one `getPlayerName` call and one
`getAmmo` call, twice in a unit's life at most.

A sample the ring has no room for is dropped (spec/records.md, "Delivery classes"). When
the `AMMO` record of a read is dropped, the agent puts the unit's mark back: a later pump
reads the unit again. Each such retry counts as one of the 600 pumps a mark waits, so the
retries end with it. `loadout_reads` counts each read.

A rearm is not read. Every fall in ammunition has a shot event. No event named an AI M-1
rearmed by a truck (LIVE, E38, docs/results/2026-11-14-e38-life-and-ammunition.md).
Whether DCS sends one when ground crew rearm a player aircraft is UNVERIFIED, an open
item for a live check. The `AMMO` record shows the load at the birth or the takeoff it
names. `getPlayerName` returns the player's name for a unit a client occupies and nil
for an AI unit (LIVE, docs/results/2026-11-17-s19-spawn-state.md); the shim drops a unit
for nil or an empty string.

### The sweep

`frame` reads the positions it owes itself, in the hook's state, each getter call under
`lua_pcall`: first the subscribed rows read without attitude, then the positions tier.
Nothing else runs between choosing a row and reading it. It writes them in one
`POSITIONS` record, after any `OBJECT` record of the frame.

- **Savings.** On every sampling frame the sweep's savings `R` grow by the row tiers'
  allowance, `A` − `c` − `E`: the frame's allowance less what births' and the
  enumeration's balance earned on it ("Tiers"). Below a scale of 1 they grow by `A` − `c`,
  or by (1 − `m`) × (`A` − `c`) while births, an enumeration, subscribed rows with
  attitude or an urgent existence check ("The pump's worth") wait for a pump. They stop
  at a full sweep's cost over `k`. A full sweep's
  cost is the sweep's fixed part plus the rows owed, at most 256, at the cost of a row; it
  is at most what one frame can ever spend on it: the smaller of `A` − `c` + 150 and the cap of `S`,
  less `F`, times 1 − `m` while any of those wait for a pump, and times 1 otherwise. Where
  the sweep would take the whole cap, it then leaves `m` of what the frame can have to
  the pump they wait for, which holds the gate's floor ("Slice") when the floor is at
  most `m` × (the cap of `S` − `F`). The sweep never waits on births or the
  enumeration, directly or through the subscribed rows that wait behind them: their steps
  leave it no debt to repay. The pump leaves `k` × `R` of the frame alone, with one
  exception: on a frame where the pump is wanted for subscribed rows read with their
  attitude ("The pump's worth"), it may spend the savings on the subscribed tier only.
  Other tiers keep the reserve. On such a frame, unless births or an enumeration that is
  due or running wait for a pump, the sweep reads no row of the positions tier, which no
  subscription names, until that pump has run.
- **Hold.** While a pump waits and the gate shut for lack of room ("Slice"), the sweep
  yields both the room and the budget that pump needs. On the frame after such a gate,
  a full sweep's cost is also at most `T` − `F` − min(max(`N` / 0.8, `N` + `r_s`), `T`),
  with the `r_s` of the floor that shut the gate ("Slice"): the sweep spends
  and saves no more, so the pump has the rest of the frame. The cap covers the savings
  as well as the spending, because the gate counts the savings `R` against what the
  frame leaves: a sweep that only spent less would save the rest and leave the pump no
  more. Savings past it are dropped. On that frame the savings also grow by at most 1 −
  `m` of `A` − `c`, the part above, so the rest of the allowance becomes credit for the
  pump: an urgent check has no balance of its own, and a sweep that saved the whole
  allowance would spend it on every frame and leave `S` under the floor for good. On
  every other frame the hold is 0 and the savings grow as above.
- **When.** A sweep's budget is the smaller of `k` × `R` and `S` − `F`. It reads the rows
  that pays for after its fixed part. It waits until that is 64 rows, or as many as a
  frame can ever pay for when that is fewer; or every row owed, once the last sweep is
  a tenth of `position_s` old. A sweep's fixed part, the record and its flush, is then
  paid about ten times a second, not on every frame. The scale `k` applies to the
  savings, so at a tenth a sweep is as large and comes a tenth as often. With full
  savings and no debt, a sweep whose fixed part alone passes its budget reads one row,
  so its costs are measured again; after a gate shut for room while a pump waits, only
  once the last sweep is a tenth of `position_s` old, so the row does not take the
  budget the hold leaves the pump (host test
  `a_starved_sweep_forces_no_row_beside_a_waiting_pump_until_it_is_late`).
- **Deadline.** The loop reads the clock every `n` rows, where `n` keeps clock reads
  under 2 % of the rows between them at the sweep's running cost a row, and is at most
  32. It stops at the first read past the budget less the running average of the time
  the sweep takes after its loop. A slow getter or a cost estimate that is too low
  therefore cannot carry a sweep past its budget by more than `n` rows, and the rows it
  did not read stay owed.
- **Cost.** The sweep plans with two running averages, each new sweep weighing 0.1: the
  cost of one row inside its loop, and its fixed part, the sweep's time outside the
  loop. The flush of `OBJECT` records queued before the sweep is not the sweep's time.
  The tier's reported cost a row is the sweep's whole time over its rows: each new
  sweep weighs 0.1, and one that is cheaper weighs 0.5.
- **A read that raises** ends the sweep. The agent leaves that row out of every tier
  until the next full enumeration finds the object again, or its existence check removes
  the row.
- **A read that gives no position**, or three zeros, counts as an unmoved read, and
  the row's existence is checked on the next pump (spec/records.md, "The object
  table"). The row is soon read less often until the check settles it.

### The pump's worth

With the sweep in `frame` the pump is called only when it has work worth its call:

- a batch's worth of subscribed rows with attitude is owed: the smaller of three calls'
  worth of rows and the rows subscribed, or the oldest owed row is past its period. A
  smaller number waits, so a pump is not called for a few rows; or births or an
  enumeration that is due or running wait and may take a batch ("Tiers": their balance
  covers one batch while a row is owed, or is at or above 0 while none is);
- or an existence check that a `S_EVENT_HIT`, `S_EVENT_BDA`, `S_EVENT_KILL` or a death
  event asked for, or a check of a row the last enumeration missed, is queued. It is
  urgent only when it was actually queued, and the pump releases the sweep's reserve for it
  unless the sweep is behind;
- or the sweep is not behind (above), and the tiers below the positions owe rows that
  cost at least three calls, or as much as a frame could spend on them. A tier (vitals
  or warehouses) whose owed rows a pump planned none of for lack of budget is
  marked, and leaves that sum for 1 s from when it was first marked. A later pump does
  not renew or restart the mark, so pumps that come more than once a second for other
  tiers cannot keep the tier out. A planned row of the tier clears the mark, and rows
  skipped because the sweep is behind or the rank is strict do not set it;
- or no birth waits and a loadout mark has its unit row ("Loadout reads"). Such a pump
  is not counted in `W` below, so the bound of 5 a second does not hold it. Marks come
  only from the birth and the takeoff of a unit a player occupies, and each pump takes
  at most 8, so a mark makes one pump;
- or they owe anything and the last pump is 1 s old.

A pump not wanted for the subscribed rows read with their attitude reads none of them:
they wait until they owe a batch's worth or their oldest is past its period, and then
for their own pump.

The agent counts births itself from the birth events, so an event that is no birth
calls no pump. The call's cost here is the running average of the calls measured, with
no decay between pumps, and 20 µs before the first. A pump that plans no row is counted
(`empty_pumps`).

The pumps a second are bounded by the work they carry. Over each 10 s window, the pumps a
second are at most 5 + `W` ÷ (3 × the call's cost), `W` the time a second the pumps spent
on batches of rows, births and the enumeration (`pump_work_us` over `window_s`, the call
`xcall_seen_us`): every pump past 5 a second carries at least three calls' worth of work,
the batch threshold above. At host costs `W` is small and the bound is about 5. In the
host model of live costs, with subscribed rows with attitude at 32 µs, the pump comes 7.8
to 8.0 times a second within it
(`with_live_attitude_costs_every_tier_holds_and_the_pump_bound_holds`); the live figure
is in docs/results/2026-11-15-sampler-live-costs.md.

Each pump makes as many existence checks as its budget pays for at the cost of a vitals
row, at least one and at most 20. The rest carry over, and the checks an event
asked for and the checks of the enumeration's missed rows share one urgent queue, in
arrival order, ahead of the slow sweep's checks.

### Batches in the pump

A batch costs a fixed part `f` (planning it, the shim's dispatch and its return) plus
its rows. The sink that takes each row reads the clock at the first and the last planned
row, and every `rows_per_clock` rows between. A row tier's cost per row is measured
inside the batch, from the first row's clock read to the last; the rest of the batch's
time is its fixed part. A row tier's batch without two clock reads, once the tier has a
cost, splits its time by that cost: what its rows did not take is its fixed part, so `f`
keeps learning where batches hold one row, and the rest lowers a cost that is too high.
A tier's first batch without two clock reads takes its time less `f` as its first cost,
so its fixed part never counts as rows (host test
`a_tiers_first_row_cost_leaves_out_the_fixed_part`). Births and the enumeration time
each step: the batch's first step holds their fixed part `f_m`, the time no other step
took, so it holds their first step as well; `f_p` is `f_m` less that first clock read's
steps at the mean cost of the batch's later steps, or `f_m` when the batch has none. Their
cost per row is the mean of the steps after the first; a births or enumeration
batch with no step after its first takes its time less the row tiers' `f`. A step over
62.5 µs, such as one `coalition.getGroups`, stays out of the cost; the first step, which
also holds the fixed part, only over 125 µs, and it then keeps the estimate of `f` as its
fixed part. A row tier's cost averages its first ten measures alike, then weighs each new
one at 0.1, so a first estimate that is off does not linger. The agent keeps a running
average of `f`, `f_m`, `f_p` and `t`, the part of `f` after a batch's last clock read;
each new batch weighs 0.1. Every tier plans with `f`, not `f_m`; a row tier's first
batch before `f` is learned plans with `f_p` and takes its time less `f_p` as its first
cost (host test `a_row_tiers_first_cost_leaves_out_the_births_first_step`). The gate's
floor `N` counts `f_m`: a pump for births pays its fixed part and one birth at least. A tier whose cost is unmeasured plans up to 8 rows when what is left
passes `f`; below a scale of 1, the row tiers' own `f`, 0 until learned, so its first
batch can measure it.

What is left of `B` for rows keeps room for closing the batch: the running average of
a close, which decays by 1 % on each pump, twice its mean deviation, and `t`. A batch plans (what is left − (`f` − `t`)) /
cost rows, so a batch rarely overruns and a pump pays `f` once per tier. The loop stops
at the first clock read that finds nothing left. A births or enumeration batch also stops
at the first clock read where what is left no longer pays its planned steps still to
come at their mean cost: a step dearer than the rest, such as one call per hundred
items, comes whole inside one batch, and the batch that met it stops there (host test
`an_enumeration_batch_behind_its_plan_stops_at_its_next_clock_read`). A row that costs more than the whole
sampling budget `B`, such as a large warehouse or one enumeration call, is taken alone
at its tier's turn. A row that costs more than what is left of `B` is taken alone when
it is the frame's first batch. Both happen only on a frame where `D` is 0, and the
overrun becomes debt. When `f` and the room for closing pass what is left, as at a
tenth of the slice, the frame's first batch takes the rows `B` allows, at least one, on
the same terms; below a scale of 1, `B` is that share of what the frame has, so they
fit it. At a scale of 1, `B` is all the frame has, `f` and the reserve the other tiers
keep included, and that first batch takes one row (host test
`a_first_batch_past_what_is_left_takes_one_row`). Its planned rows bound it, not the clock. The report counts all of these
as `lone_rows`.

`rows_per_clock` is the smallest whole number that keeps clock reads under 2% of a
sweep: the cost of one clock read, measured once when the link opens as the mean of
64 reads, over 2% of the cheapest tier's cost per row.

A unit moved when its position changed by more than 0.5 m since its last sample. A
unit that moved and then reads less than 0.5 m from its last sample has stopped: the
agent writes its attitude once.

The DLL reads the rows of vitals, and of positions without attitude when the pump reads
them, inside the pump: the plan gives it the object IDs, and it calls each getter under
`lua_pcall`. For a vitals row that wants its flight state the plan's value carries a
flag, and the DLL calls `Object.inAir` on the unit, from the shim's function list, after `getLife`; an
`inAir` that raises leaves only the flight state out of that row. The shim's own loops read the other tiers under `pcall`, one call per
batch. A batch that raises stops at the row that raised: the agent leaves that row out
of every tier until the next full enumeration settles it, and goes on with the next
batch.

### Achieved period

A tier's sweep completes when its cursor has passed every row the table held when the
sweep began, or when no row after the cursor is due on this sweep. The achieved period
is the real time between the last two completions, and for the first sweep the time
from the tier's start to its completion; or, when it is longer, the time since the last
completion, so a tier that stalls shows its stall as it grows. While an enumeration
runs, a vitals pass can wait for it; the period then shows the wait. A tier that has owed
rows and never completed a sweep reports the time since the first sampling frame on
which it owed them, so a tier that gets no rows shows a period that grows. A period is 0
only for a tier that has never owed rows. A tier with no rows completes once per target
period. The enumeration's period runs from one `ENUM_BEGIN` to the next of two
enumerations that both ended, and before the first ends, from when the first was due;
while an enumeration runs it grows from the last ended one's `ENUM_BEGIN`, so it reads
up to the period plus the enumeration's duration. The agent writes each in the status
block (spec/transport.md) and in the `sampling` LOG.

The slow sweep, of the life of the rows read once in twelve vitals sweeps,
completes when the vitals tier has completed twelve sweeps. Its achieved period is
reported in the `sampling` LOG in the same way: the longer of the last slow sweep's time
and the time the running one has taken, and 0 before any such row was owed.

A tier that reads a row only on its turn, in one of every `every` of its sweeps (an idle
unit's position, a row's slow life), decides each place once per sweep. A batch
that passes the end of the list reads the places after the end in the next sweep: the
batch's close completes the sweep, and those places are decided against the new count.
So every row is read once in each `every` consecutive sweeps, and the slow sweep's period
is the time `every` sweeps took, in which every row was read once.

The status block has no period for subscribed positions. A sidecar measures it from
the samples of the subscribed objects. The agent bounds the
age of every subscribed row at 1.2 s plus one pump wait.

## Full enumeration

An enumeration starts:

- on the first sampling frame of a mission generation;
- on the first sampling frame after a `HELLO`;
- on an `ENUMERATE` command;
- when `enumeration_s` has passed since the last one began.

One that is due while another runs, or while its `ENUM_END` is held for missed rows being
checked (spec/records.md, "Layout: ENUM_END"), waits for it. A running enumeration ends
with no `ENUM_END` when the mission generation changes. A held end is dropped, with no
`ENUM_END`, when the generation changes, the agent detaches or a new `HELLO` arrives, and
is abandoned when the hold lasts one enumeration period (`enum_end_abandoned`). A
detach or a `HELLO` does not stop an enumeration still running: it carries on and writes
its rows and its `ENUM_END`, and the enumeration the `HELLO` queued starts after it. A
new sidecar that never read that `ENUM_BEGIN` counts the `ENUM_END` refused and uses
nothing from it (spec/records.md). The hold counts in the enumeration's duration. The
sidecar then has an `ENUM_BEGIN` with no end, and uses nothing from it (spec/records.md).

It reads `coalition.getGroups(side, category)` for each coalition and group category,
then `coalition.getStaticObjects(side)` for each coalition, one call at a time, then
each group's units, and last the FARP statics this generation's `STATIC_SPAWN`s made
("Tiers"): one `isExist` for each airbase entry of a spawned FARP that is not a
tombstone, and its row as for a static when that is true, one item each. An entry that
is not a spawned FARP costs no call and no item. Each call is one row of the tier's
cost, and each unit one more.
For each unit and static it reports the row: a new row it adds as a birth would gets an
`OBJECT`; a row the table has gets an `OBJECT` with the enumeration's number or its ID
in a `SEEN` record (spec/records.md, "Layout: SEEN"). A known object costs the shim one
call into the agent, which also counts the item and reads the clock every
`rows_per_clock` items. The agent keeps each row's `OBJECT` payload encoded, and patches
the enumeration's number into it; it encodes the payload again when the row's entities
change, and an empty payload makes the row's next report a full `OBJECT`.

An enumeration that took the `full` flag writes `OBJECT` for every row. The flag is set
by an `ENUMERATE` command, by every `HELLO` and by every event-class record other than a
`LOG` that the link drops, at the moment of the drop, and the next `ENUM_BEGIN` takes it. A `HELLO` that
arrives while an enumeration runs does not change the enumeration's mode, and the
running enumeration continues: it writes `OBJECT`, not `SEEN`, for each row it has not
sent in the new attach, because no `OBJECT` for the row was queued since that `HELLO`.
The enumeration the `HELLO` queued starts after it and takes the flag.

## Commands

| Opcode | Effect |
|---|---|
| `ENUMERATE` | Starts an enumeration, or one more after the one in progress |
| `RATES` | Sets the tiers' target periods; 0 keeps the `agent.toml` default |
| `SUBSCRIBE` | Replaces the subscribed set: the bound rows of the listed entities, their period and the attitude flag |
| `BIND` | Sets `entity` or `group_entity` on table rows (spec/commands.md) |

Rates and subscriptions belong to the sidecar that set them: the agent drops them when
a sidecar of another boot attaches (spec/transport.md, "Attaching").

## Reporting

Every 10 s of real time while attached, the agent writes a `LOG` at `info` with the
message `sampling` and these `data` keys:

| Key | Meaning |
|---|---|
| `share` | The agent's time over real time in the window, system-call frames and events included, commanded work excluded |
| `events_us` | The agent time of the events handled in the window, µs, which `share` includes: a spawn's births arrive as events in the frame that spawns |
| `window_s` | The window's real time, seconds. Over a span, the agent's mean is the sum of `share` × `window_s` over the sum of `window_s` |
| `syscall_per_s` | `C` |
| `debt_us`, `credit_us` | `D` when above 0, and the credit when `D` is below 0 |
| `pumps`, `frames` | Frames in the window that called the shim's pump, and all frames |
| `frames_over_250`, `syscall_over_250`, `frame_max_us` | Frames whose agent time ("Slice": commanded work left out) passed 250 µs, the per-frame cap, counted exactly since the last report, and of those the system-call frames; and the longest agent time of one frame, µs. The histograms' bucket edge is 256 µs, so they cannot place a p99 against 250 µs. A report counts frames up to the one before it |
| `gap_max_s` | The longest real time, s, between the starts of two consecutive frames the agent pumped in the window. A gap that spans a report boundary counts in the window where it ends; the first frame after attach adds none. The positions check uses it to find stall windows, which a frame count cannot show |
| `empty_pumps` | Pumps in the window that planned no row. They are in no frame count below |
| `check_pumps`, `check_overrun_us` | Of those, the pumps that made existence checks, and the most one ran past `B`. At least one check goes out whatever the budget, so such a pump may pass it |
| `slice_us` | `S` of the last frame |
| `rows` | Rows in the table |
| `births` | Births the shim holds, waiting to be resolved |
| `position_s`, `vitals_s`, `warehouse_s`, `enumeration_s` | The achieved periods |
| `forgiven_us` | Debt dropped by the cap in the window |
| `scale` | `k` |
| `overrun_us` | The most a frame's sampling ran past `B` in the window, among frames that swept rows (tiers 3 to 7), a frame with checks included |
| `row_frames`, `overrun_frames` | Frames in the window that swept rows, and of those the frames whose sampling ran past `B` by more than `clock_interval_us`. A frame that made existence checks and also swept rows is a row frame, and its time includes the checks'; only a frame that made checks and no row is a check pump |
| `overrun_sum_us` | What those overrun frames ran past `B` in all, µs |
| `lone_rows` | Frames in the window that took a batch past what was left of `B`: one dear row, or a first batch whose fixed part alone passed it ("Tiers") |
| `maintenance_frames`, `maintenance_overrun_us` | Frames in the window that resolved births or ran the enumeration, and the most one ran past `B`. Their steps are single DCS calls, such as one `coalition.getGroups`, which the clock check cannot split |
| `clock_interval_us` | What `rows_per_clock` rows of the cheapest tier cost: the most sampling can run past `B` between two clock reads |
| `cost_births`, `cost_enumeration`, `cost_subscribed`, `cost_positions`, `cost_stopped`, `cost_vitals`, `cost_warehouses` | Each tier's running cost per row, µs |
| `birth_step_p50_us`, `birth_step_p99_us`, `enum_step_p50_us`, `enum_step_p99_us` | The upper edge of the histogram bucket (spec/transport.md, "Metrics") holding the p50 and p99 of one birth step (one object's reads) and one enumeration step (one DCS call, or one object), since the agent started |
| `birth_step_max_us`, `enum_step_max_us` | The longest such step in the window |
| `batch_us` | The running estimate of a batch's fixed part: planning it, the shim's dispatch and its return, apart from its rows |
| `xcall_seen_us` | The running average of the calls measured, µs: the first call measured sets it, each later call weighs 0.1, each counts at most 62.5 µs, with no decay between pumps. It reads 0 before the first pump, when the pump's worth uses 20 µs. The call the pump bound uses ("The pump's worth"), and the base of the gate's floor ("Slice") |
| `pump_work_us` | The pumps' batches in the window, from plan to close, µs: rows of every tier the pump reads, births and the enumeration. `W` of the pump bound ("The pump's worth"); the call share is `pumps` × `xcall_seen_us` over `us_xcall` + `us_pump` |
| `xcall_us`, `close_us` | The running estimates of the cross-state call and of closing a batch. Each takes at most a quarter of 250 µs from one measurement and decays by 1 % on each pump, so one slow call cannot stop sampling. `xcall_us` also decays on a frame where the gate's `reach` is below 3 × `x` ("Slice") |
| `starved` | Frames in the window whose fixed work reached the allowance `A`; when above 0 the agent also logs a warning (spec/config.md) |
| `clamped_pumps` | Pumps in the window the gate opened under the clamp of its floor ("Slice"): the frame left less than `N` + `r_s`, one measured call, a batch's fixed part, its close and any forced subscribed row, which pass 0.8 of the most a frame can have |
| `us_fixed`, `us_xcall`, `us_pump`, `us_syscall` | Where the window's agent time went, µs: from the start of `frame` to the slice on frames that are not system-call frames; the cross-state calls; the pumps; the system-call frames. With the tiers' times they do not add up to the window's agent time: the rest is the end of each frame |
| `us_births`, `us_enumeration`, `us_subscribed`, `us_positions`, `us_stopped`, `us_vitals`, `us_warehouses` | Each tier's time in the window, µs: its batches from plan to close, and the sweeps for positions |
| `rows_births`, `rows_enumeration`, `rows_subscribed`, `rows_positions`, `rows_stopped`, `rows_vitals`, `rows_warehouses` | Each tier's rows in the window |
| `due_vitals`, `swept_vitals` | Vitals rows due in the window at the target period, the rows of one vitals sweep × `window_s` / the target; and the rows the vitals cursor read, without the reads an event mark asked for, which `rows_vitals` includes. The vitals period as a rate is the target × `due_vitals` / `swept_vitals`, each summed over the windows of a span ("Starvation guard") |
| `idle` | Units and movable statics read once in five position sweeps |
| `marked_life` | Rows marked for a read of life that still wait |
| `life_sweep_s` | The achieved period of the slow sweep of life ("Achieved period") |
| `sweeps` | Sweeps of positions in `frame` in the window |
| `sweep_row_us`, `sweep_batch_us` | The running cost of one row inside the sweep's loop, and of a sweep outside its loop. `cost_positions` is the sweep's whole time over its rows |
| `sweep_cut` | Sweeps in the window that their deadline stopped |
| `sweep_overruns`, `sweep_overrun_us` | Sweeps in the window that ran past their budget by more than the rows between two clock reads cost, and the most a sweep ran past it |
| `sweep_forced` | Sweeps in the window that read one row because their fixed part alone passed their budget ("The sweep"). They are in neither of the two counts above |
| `sweep_wait_subscribed`, `sweep_wait_batch`, `sweep_wait_debt`, `sweep_wait_fund`, `sweep_wait_slice` | Sampling frames, not system-call frames, in the window on which the sweep in `frame` owed rows and read none, by why: the pump for the subscribed rows read with their attitude goes first; the budget paid for fewer rows than the sweep's minimum; the savings paid for a row but the slice, cut by the repayment of debt `r`, did not, and without `r` it would have; the savings did not yet pay for a row; the savings paid for a row but `S` − `F` did not, with no repayment to blame ("The sweep") |
| `maintenance_us` | The births' and the enumeration's balance at the window's end, µs, from −`L` to 250: `L` is the larger of `overhead_share` × 10⁶ and 1,000 ("Tiers") |
| `maintenance_forgiven_us` | The births' and the enumeration's time in the window that passed their balance's bound, µs: forgiven, and not the row tiers' debt ("Tiers") |
| `gone_dead`, `gone_removed`, `gone_missing` | Rows that left the table after an existence check, since the agent started, by the reason the reads gave (spec/records.md, "The object table") |
| `classifier_anomalies`, `classifier_faults` | Since the agent started: `classifier_anomalies` counts existence checks whose reads gave no decision, including a death-event mark over a `MISSING` or anomalous result. `classifier_faults` counts rows that left as `REMOVED` and that a death event named, whether by a mark at the check or by a later event (spec/records.md, "Death events") |
| `enum_end_abandoned` | Since the agent started: enumerations whose hold on pending misses lasted one enumeration period and ended with no `ENUM_END` (spec/records.md, "Layout: ENUM_END") |
| `loadouts_waiting` | Loadout marks waiting for a pump now ("Loadout reads") |
| `loadouts_dropped`, `loadout_reads` | Since the agent started: marks dropped because the list was full, and loadout reads made, a retry after a dropped `AMMO` counted again ("Loadout reads") |
| `marks_cleared` | Since the agent started: death-event marks cleared because `isExist` returned true at its check |
| `revivals` | Since the agent started: objects of the dead set that were found alive and added again (spec/records.md, "The object table") |
| `pending_destroy` | IDs in the pending-destroy set now (spec/commands.md, "A destroy while paused is pending") |
| `pending_deaths` | Since the agent started: `DEAD` events that named an ID in the pending-destroy set |
| `pending_overflow` | Since the agent started: destroyed IDs not kept, over the set's 65,536 or past the 4,096 the agent reads from one `destroyed` array |
| `pending_expired` | Since the agent started: IDs dropped from the set after 60 s of unpaused model time while DCS still had them |
