#!/usr/bin/env python3
"""probe.py: what heading a v5 bot wants in a set-up position, without playing the fight out.

  probe.py --ship Montana --vs Montana --d 12000 [--angle 0] [--reload 1] [--dur 20]
  probe.py --s tools/scenarios/x.json [--dur 20]

Head-on set-up: both ships on one line `d` apart, each `angle`/`vs-angle` degrees off the bearing to the other,
guns at `reload` (0 just fired, 1 loaded). Prints each bot's first duel pricing and its wanted heading over time,
in degrees off the bearing to its target."""
import argparse, collections, json, os, re, subprocess, sys

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))


def scene(name):
    for d in os.listdir(os.path.join(ROOT, "assets/Ships")):
        p = os.path.join(ROOT, "assets/Ships", d, name + ".tscn")
        if os.path.exists(p):
            return "res://" + os.path.relpath(p, ROOT)
    sys.exit(f"no scene {name}.tscn under assets/Ships")


def build(a):
    cx, cz = a.at
    ships = {}
    for k, (name, side, ang, rel, team) in enumerate([(a.ship, -1, a.angle, a.reload, "0"), (a.vs, 1, a.vs_angle, a.vs_reload, "1")]):
        path = scene(name)
        hdg = (90 if side < 0 else 270) + ang
        ships["a" if k == 0 else "b"] = {"team": team, "player_id": "a" if k == 0 else "b", "ship": path, "is_bot": True, "aptitude": 1,
            "spawn_position": 0, "pos": [cx + side * a.d / 2, cz], "heading_deg": hdg, "speed": a.speed, "identified": True,
            "reload": [rel] * 8}
    return {"scenario": {"duration_s": a.dur, "elapsed_s": 300, "trace": ["a", "b"], "log_dt": 1.0}, "team": ships}


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--s")
    p.add_argument("--ship", default="Montana")
    p.add_argument("--vs", default="Montana")
    p.add_argument("--d", type=float, default=12000)
    p.add_argument("--angle", type=float, default=0)
    p.add_argument("--vs-angle", type=float, default=0)
    p.add_argument("--reload", type=float, default=1)
    p.add_argument("--vs-reload", type=float, default=1)
    p.add_argument("--speed", type=float, default=15)
    p.add_argument("--at", type=float, nargs=2, default=[-6000, -11000])
    p.add_argument("--dur", type=float, default=20)
    p.add_argument("--seed", type=int, default=1)
    p.add_argument("--godot", default=os.environ.get("GODOT", "godot"))
    p.add_argument("--all", action="store_true", help="every pass, not only changes")
    a = p.parse_args()
    os.makedirs(os.path.join(ROOT, "build/probe"), exist_ok=True)
    if a.s:
        res = "res://" + a.s
    else:
        out = os.path.join(ROOT, "build/probe/probe.json")
        json.dump(build(a), open(out, "w"), indent=1)
        res = "res://build/probe/probe.json"
    env = dict(os.environ, SHIPS_BOT5_TEAMS="all", SHIPS_BOT5_DUEL_TRACE="1", SHIPS_BOT5_PROBE="1")
    log = os.path.join(ROOT, "build/probe/probe.log")
    with open(log, "w") as f:
        subprocess.run([a.godot, "--headless", "--path", ROOT, "--fixed-fps", "12", "--server", "--port", "39871", "--botmatch", res,
            "--seed", str(a.seed), "--no-replay", "--gun-matrix-cache", "--point-table-cache", "--no-live-mods"],
            stdout=f, stderr=subprocess.STDOUT, env=env, timeout=1200)
    report(open(log, errors="ignore").read().splitlines(), a.all)
    print(f"\nlog: {log}")


def report(lines, every):
    clk, names, reload = None, {}, {}
    for l in lines:
        m = re.match(r"SCN start.*clock ([\d.]+)", l)
        if m:
            clk = float(m[1])
        m = re.match(r"SCN t=\s*[\d.]+ (\S+) hp=.* id=(\d+)", l)
        if m:
            names[m[2]] = m[1]
    if clk is None:
        print("\n".join(l for l in lines if "ERROR" in l or "panicked" in l) or "no SCN start: scenario did not run")
        return
    duel = collections.defaultdict(list)
    for l in lines:
        m = re.match(r"DUEL5 t=(\d+) \S+ id=(\d+) off=(-?\d+) bear=(\d+) reply=(\S+) \S+ (\S+) d=(\d+) hdg=\S+ h=\S+ dealt=(\d+) taken=(\d+) "
                     r"kill=(\S+) die=(\S+) .*lethal=(\S+) score=(\S+)", l)
        if m:
            duel[m[2]].append((float(m[1]) - clk,) + m.groups()[2:])
    picks = collections.defaultdict(list)
    for l in lines:
        m = re.match(r"DUEL5P t=([\d.]+) \S+ id=(\d+) pick=(\S+)", l)
        if m:
            picks[m[2]].append((float(m[1]) - clk, m[3]))
    for sid, rows in duel.items():
        t0 = rows[0][0]
        first = [r for r in rows if r[0] == t0]
        pick = picks[sid][0][1] if picks[sid] else "?"
        print(f"\n{names.get(sid, sid)}: duel pricing at t={t0:.0f} s, d={first[0][5]} m (off = degrees off the bearing to the target)")
        print(f"  {'option':10} {'off':>5} {'bear':>4} {'reply':>8} {'dealt':>7} {'taken':>7} {'kill':>6} {'die':>6} {'score':>7}")
        for t, off, bear, reply, name, d, dealt, taken, kill, die, lethal, score in first:
            mark = " <" if name == pick else ""
            print(f"  {name:10} {off:>5} {bear:>4} {reply:>8} {int(dealt)/1e3:6.1f}k {int(taken)/1e3:6.1f}k {kill:>6} {die:>6} {float(score):7.3f}{mark}")
        seq = " ".join(f"{t:.0f}:{p}" for t, p in picks[sid])
        print(f"  picks: {seq}")
    gates = collections.defaultdict(list)
    for l in lines:
        m = re.match(r"DUEL5G t=([\d.]+) id=(\d+) gate=(\S+)(?: uturn=(\S+) hp=(\S+))?", l)
        if m:
            gates[m[2]].append((float(m[1]) - clk, m[3], m[4], m[5]))
    for sid, rows in gates.items():
        print(f"\n{names.get(sid, sid)}: duel gate (runs only under fire and when a turn-away costs > 1/3 hp)")
        last = None
        for t, g, u, hp in rows:
            if g != last:
                print(f"  {t:5.1f} {g:15} " + (f"turn-away taken {float(u)/1e3:.1f}k of hp {float(hp)/1e3:.1f}k" if u else ""))
            last = g
    tl = collections.defaultdict(list)
    for l in lines:
        m = re.match(r"PROBE5 t=([\d.]+) id=(\d+) d=(\d+) off=(-?\d+) want=(\S+) why=(\S+) duel=(\S+) thr=(\S+) astern=(\S+) ready=(\S+) speed=(\S+)", l)
        if m:
            tl[m[2]].append((float(m[1]) - clk,) + m.groups()[2:])
    for sid, rows in tl.items():
        print(f"\n{names.get(sid, sid)}: wanted heading (off = now, want = wanted, degrees off the target bearing)")
        print(f"  {'t':>5} {'d':>6} {'off':>5} {'want':>5} {'why':18} {'duel':10} {'thr':>4} {'guns':>5} {'speed':>5}")
        last = None
        for t, d, off, want, why, dn, thr, astern, ready, speed in rows:
            want = "0" if want == "-0" else want
            off = "0" if off == "-0" else off
            key = (want, why, dn, ready)
            if every or key != last:
                print(f"  {t:5.1f} {d:>6} {off:>5} {want:>5} {why:18} {dn:10} {thr:>4} {ready:>5} {float(speed):5.1f}")
            last = key


if __name__ == "__main__":
    main()
