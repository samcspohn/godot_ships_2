#!/usr/bin/env python3
# usage: station_stats.py dir [ship ...]  per bot and engage mode: station geometry, ttd/ttw, flank shift (exposure_stats "st")
import glob, json, sys
from collections import defaultdict

d = sys.argv[1]
want = sys.argv[2:] or ["Montana", "Yamato"]
acc = defaultdict(lambda: defaultdict(float))
bins = defaultdict(lambda: defaultdict(lambda: None))

def addb(key, name, b):
    cur = bins[key][name]
    t = b["t"]
    bins[key][name] = [x + y for x, y in zip(cur, t)] if cur else list(t)

for f in glob.glob(d + "/t*_s*.json"):
    m = json.load(open(f))
    v5 = int(f.split("/")[-1][1])
    team = {s["player_name"]: s["team_id"] for s in m["ships"]}
    for k, r in m.get("exposure", {}).items():
        ship, name = k.split("|")[1], k.split("|")[2]
        if ship not in want:
            continue
        side = "v5" if team.get(name) == v5 else "v4"
        for mode, s in r.get("st", {}).items():
            if not (mode.startswith("engage") or mode.startswith("Fight")):
                continue
            key = (side, ship, mode)
            for n, v in s.items():
                if isinstance(v, dict):
                    addb(key, n, v)
                else:
                    acc[key][n] += v

def pct(b):
    t = sum(b) or 1
    return " ".join("%4.0f%%" % (100 * x / t) for x in b)

for key in sorted(acc):
    a, b = acc[key], bins[key]
    t = a["t"] or 1
    print("%s %s %s: %.1f h, lit %.0f%%" % (key + (t / 3600, 100 * a["lit"] / t)))
    for n, label in [("me_st", "me→station 2km"), ("st_near", "station→nearest"), ("st_los", "station LOS 0..8"),
                     ("ttdw", "ttd/ttw <.5 <1 <2 <4 <8 >8 none"), ("lat_shift", "lateral shift 2km"), ("mid_off", "mid spawn |lat| 2km")]:
        if b[n]:
            print("  %-32s %s" % (label, pct(b[n])))
    if a["flanked"]:
        print("  crossed flank %.0f%% of flank-spawned time" % (100 * a["crossed"] / a["flanked"]))
