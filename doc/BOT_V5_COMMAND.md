# Bot v5.1: the hub commands

Draft 2026-12-02, branch `bot-overhaulv5.1`. Replaces the 2026-11-12 decision "hive = compute hub, not a chess commander".

The hub places every bot. Bots execute: sail, tuck or peek, shoot, dodge.

## 1. Battle line (per team, every pass)

- Frame: the axis from own spawn to enemy spawn. u = lateral, v = depth.
- Reach field: per 300 m cell, the weighted enemy dpm on each class's reference hull.
  - Sources are TeamField's: tracks at their believed position, weighted by certainty.
  - Rows come from the gun matrices, so islands already bend the field.
- The line is per 1 km lateral lane: the deepest cell each class can hold under its tolerance.
  - Smoothed across lanes with a max slope, so it is a curve, not a straight line.
  - A lane with no enemy reach runs deep, which opens the route around and behind the enemy.
- Rebuilt every pass from belief. Sinks and moves reshape it.

## 2. Formation (every 5 s, with hysteresis)

- Groups: enemy tracks clustered (the old k-means, no roles).
- Crossfire slots per group: a centre and two wings. The wings are at least 60° apart at the group (aim for 90°).
- Assignment by class:
  - **BB:** wing and centre slots, in open water on the line at their band.
  - **CA:** islands. For each island near the line, each side (berth arc) is scored on:
    - a tuck exists against the group's reach;
    - a shot at the group;
    - the crossfire bearing it adds.

    The CA gets an island and a side.
  - **DD:** spot slots spread laterally ahead of the line, limited by concealment. Scored on enemies lit that allies can shoot. No overlap.
- Greedy assignment by value, with a switching cost and a hold time.

## 3. Push (every pass)

Each slot has a depth along its crossfire bearing. The hub advances it 1 km while it is safe, and backs it 1 km when it is not. A slot is safe when either holds:
- **Stealth:** the slot cell is unseen at the bot's concealment.
- **Survivability:** the predicted ttd at the slot is at least ttw × margin, with fire shared among allies in reach.

The centre stops before it is crossfired (see open question 1).

## 4. Bot execution

- Sail to the slot. A bot is exposed only on the way to cover, or when it holds a clear advantage (the survivability test).
- At cover:
  - **Tuck:** take the point on the cover that blocks the most incoming fire. Outgoing fire comes second.
  - **Peek:** when it is safe (survivability or stealth), slide out on the same cover to the nearest point with a shot. Slide back in when threat rises.
- Cover is kept while it still blocks the guns that reach it. When it fails, the hub re-solves that bot's slot, which may mean a new cover.
- No disengage leg. A threatened bot goes to cover, never into open water.

## Cut

- Disengage posture and kite legs, ring kite.
- Brawl ladder: push, march, tuck, stand, camp.
- cover_first / prefer ladder, checkpoint ratchet, hops.
- station.rs as the selector. Its value and exposure math stay as scorers.

## Kept

- EnemyService and priority targeting (who to shoot).
- TeamField, features (islands, berths, gaps).
- cover.rs primitives: cover_safe, tuck, mesh refine.
- Stance, dodge, torpedoes (fired from the slot), spotter planes, smoke, gunnery.

## Decisions (2026-12-02)

- Centre stop: a slot stops where the enemy guns reaching it span more than 90°. This applies to every open slot.
- No cover in reach: keep the kite leg as the last resort.
- Every bot obeys the hub; aptitude does not loosen orders.
- Work happens on `bot-overhaulv5`. `bot-overhaulv5.1` holds the v4 priority and brawl port for reference.

## Restart: columns (2026-12-02)

The first cut (`commander.rs`, crossfire fans per enemy group, slot depth by safety) looked wrong in play and was removed.
- There was no spread in the middle.
- Stations landed among the enemy.
- Bots cycled between pushing and kiting.

The cycling came from the disengage rule. Time to win is priced as sinking every shooter alone, so any lit ship disengages.

Starting over:
- `bot5/line.rs`: the battle line runs perpendicular to own spawn → enemy spawn, across the map's full width.
  - It is split into one equal column per living bot, dealt in lateral order. A sinking re-deals the columns and keeps the order.
- Every place a bot can be sent lies in its column:
  - fighting stations, the shot ring and the scan's kite;
  - island cover (also after tuck);
  - kite legs, in the plan and per tick;
  - torpedo-run stations;
  - the disengage last resort.
- The station window is measured from the nearest point of the column, so a bot outside its column still gets a station there.
- `run_pass` was rewritten lean.
  - Cut: ring kiting, brawl flags, flank filtering, ally station spacing, the DD spot ladder and spot contracts, BB telemetry and most traces.
  - `resolve` lost the island orders and zones.
- Debug: column edges, the followed bot's brighter, and `column` in the summary.
