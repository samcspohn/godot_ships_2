# Navigator steering search

Replaces the steering candidate list (about 22 rollouts of up to 150 s per replan) with best-first over six paths.
Paths do not branch: each starts with one move and then follows fixed rules through land contact. Best-first only
decides which path to run on next. The torpedo override keeps the candidate list for now.

Code: `gdextension/ships_core_rs/src/nav/navigator/search.rs`. Lab tests: `test/test_ram_turn.gd` (route),
`test/test_stance_heading.gd` (heading and stop, against the candidate list).

## Goals

| goal | when | done at | cost |
|---|---|---|---|
| route | normal following | on the route, leg clear | time + `route_left` |
| heading | stance (`heading_weight > 0.5`) | bow within 15° of the heading, run-out of one turning circle clear | time + turn estimate |
| stop | at the target with throttle 0 | stopped, not touching | penalties only: the desired coast wins unless it meets land |

- Heading paths follow at the stance throttle (negative for astern stances); turn holds use the ahead throttle or full astern.
- Heading adds a seventh path: hold the heading at throttle 0, charged `STOP_HEADING_S` (60 s) because the stance asked
  for way on. It wins only when every moving path meets land (an astern stance with land astern).
- Torpedoes present: the candidate list (`nav_goal_torp`).
- `set_search_heading(false)` sends heading and stop goals back to the candidate list (lab A/B).

## Why six moves are enough

The route is pulled tight around islands at clearance distance, so following it is the right plan unless:
- the hull's heading or speed is wrong for it, or
- a corner is sharper than the turning circle.

Off the route, the only decisions are which side to turn, for how long, and ahead or astern. Half rudder is a shorter
burst of full rudder: the rudder takes `rudder_response_time` to swing anyway.

## Moves

`{left, follow, right} × {ahead, astern}`

| move | rudder | throttle |
|---|---|---|
| left / right ahead | full, as a turn sense | desired |
| follow ahead | route follower (`rudder_to_heading` onto the next waypoint) | desired |
| left / right astern | full, as a turn sense | full astern (-1) |
| straight astern | route follower, stern first | full astern (-1) |

Straight astern backs along the route, so it is only offered when the next waypoint is within 3 turning circles.

**Turn sense.** With sternway, the same turn needs the rudder on the other side (`sense_rudder`). The rudder shifts
when the hull's direction of travel reverses, and the shift costs the rudder travel time, because the hull sim carries
the rudder angle.

## Path rules

- A turn move holds full rudder (as a turn sense) until the bow bears on the next waypoint, then follows the route.
- **Bow ram** (leading end touches end-on, |fwd · normal| ≥ 0.6): reverse the engine; the rudder swings the bow toward
  the waypoint. Stop backing when:
  - the hull is clear of land and a full-rudder turn ahead toward the waypoint clears the ground (turning circle centre
    farther from ground than radius + half the length), with the hull stopped or going astern; or
  - the hull is parallel to the shore, or aligned.
- **Stern ram**: go ahead, same rule.
- A turn astern stops backing on the same turn-clear test: the 3-point turn's switch point.
- **Side-on touch** drops the path. So does an end-on touch when rams are off.
- A path that starts in contact may keep touching until it clears, so a ship already against land can back off.

## Segments

- A path advances by `SEG_S = clamp(rudder_response_time / 2, 3, 8)` per step, the same at any speed.
- The integration step is `SIM_DT`, or `PHYSICS_DT` while touching land (ground drag at a coarse step zeroes the
  velocity).

## Cost

`g = elapsed time + soft clearance penalty + RAM_COST_S × rams`

- A ram is a free brake: no damage, and the motion core stops the hull. Its real cost is the time, which the path
  already counts.
- `RAM_COST_S` (10 s, env `SHIPS_RAM_COST`) is a margin for closed-loop error. At 0 the plan picks rams that are
  only marginally faster than turning, then flips between them.
- The steering output is the path's first command actually issued, not the move's label: against a wall, the "ahead"
  path rams at t=0 and is forced astern.
- The soft clearance penalty is the existing one: the path's closest approach to land, from hard to soft clearance,
  scaled to `SOFT_TERRAIN_PENALTY`.
- Root moves only, for commitment:
  - turning the other way from the current turn costs `max(3 s, 2 × rudder_response_time)`;
  - reversing the engine order costs the existing throttle-flip / engine-commit penalty;
  - any astern order in a path, a ram's forced backing included, costs `FORBID_REVERSE_PENALTY_S` once when the
    behaviour forbids reversing (charged per path, not per root move: otherwise ramming launders it);
  - leaving the previous replan's path within 2 s costs `SWITCH_S` (10 s): near-equal paths otherwise trade places
    every replan.

## Estimate to go

- Other paths: `route_left` (distance / cruise speed, turn angle × turning radius / speed, and spin-up).
- Paths backing off after a ram: the **from-rest table**.

### From-rest table

After a ram, the motion core zeroes the speed into the shore and the power. Ground drag kills the slide along the
shore within a second. So the ship restarts from rest, with only the rudder angle left from before.

In open water, motion from rest does not depend on where the ship is or which way it points. So one set of
trajectories per hull, rotated and moved onto the contact point, is exact until land.

- Built per navigator when its params change.
- Rudder at impact {-1, 0, +1} × the six moves, with straight ahead standing in for follow.
- 120 s, sampled every 1 s: offset in the hull's frame, heading change, speed.

The estimate walks each row's samples placed at the contact. It stops at the first sample where:
- the bow bears on the next waypoint, moving the plan's way: candidate `t + route_left`;
- the hull touches land end-on: another ram, candidate `t + route_left + RAM_COST_S`;
- the hull touches land side-on: the row is discarded.

The cheapest candidate is the path's estimate. No integration is needed.

## Goal

A path is done when either:
- the route is sailed; or
- it is on the route: not touching, moving the plan's way, bow within 15° of the next waypoint's bearing, and the leg
  to that waypoint ray-tests clear. Its cost is `g + route_left`;
- it passes `PLAN_MAX_S`.

**Leg ray test.** Sphere-trace along the leg on the grounding map (`hull_ground` at the ship's draft):
- check the centre and both sides at half the beam;
- step by the distance to grounding minus half the beam, at least half a cell.

Legs after the first are trusted: the route was built with clearance.

**Fast follow.** If the ship itself is on the route with the leg clear, the answer is follow, with no search.

## Search

- Start the six paths at the hull. Cost of each is `g + estimate`.
- Loop: take the cheapest live path. Stop if it is done. Otherwise run it one segment on and re-cost it.
- Stop at `SEGMENT_CAP` segments over all paths; the answer is then the cheapest live path (`open`).
- If every path is dropped, the answer is the path that was dropped latest (`blocked`).

Worst case is six full rollouts. Usually one or two paths run to the end and the rest stop after a few segments.

The output is the first move of the best path, through the existing steering cache (reused up to 1 s while the hull
stays on the predicted path; expires when the first move gives way to the follower, or at the first ram).

## Ships

Ship avoidance (`steer_around_ships`) still runs first and returns early on any conflict. It already uses an
oriented-box test against each ship's straight-line forecast. The search does not test ships.

## Telemetry

`steer_why`:
- `follow`: fast follow;
- `search`: a goal was found;
- `open`: budget out, cheapest live path;
- `blocked`: every path dropped.

bot5 counts `nav_steer_{search,follow,open,blocked,scored,least_bad}` and `nav_goal_{route,heading,stop,torp}`. The `drive` frame phase is the perf gate.

## Constants

| name | value | note |
|---|---|---|
| `SEGMENT_CAP` | 90 | segments per replan, all paths |
| `PLAN_MAX_S` | 150 s | path length |
| `SEG_S` | `clamp(rudder_response_time / 2, 3, 8)` | per hull |
| `ON_ROUTE_RAD` | 15° | goal heading tolerance |
| `END_HIT` | 0.6 | end-on vs side-on touch |
| `RAM_COST_S` | 10 s | per ram; the candidate list keeps a 1000 s ram tier |
| `SWITCH_S` | 10 s | leaving last replan's path |
