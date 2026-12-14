#!/usr/bin/env python3
"""usage: vs_lineup.py <vs_out_dir> [min_n]
Win/loss vs lineup and spawn for make vs batches. Both teams share the slot->hull deal per seed;
team 1 slot k is the point reflection of team 0 slot k, so team 0 slot k faces team 1 slot 11-k."""
import json, math, sys, glob, os
from collections import defaultdict

out = sys.argv[1]
MIN_N = int(sys.argv[2]) if len(sys.argv) > 2 else 40
SHORT = {'Des Moines': 'DM', 'Kaiser Wilhelm': 'KW', 'Shimakaze': 'Shima', 'Smolensk': 'Smol'}

def flank(slot, n):
    return ('L', 'C', 'R')[min(2, slot * 3 // n)]

def dealt(s):
    return s['main_damage'] + s.get('torpedo_damage', 0) + s.get('sec_damage', 0)

ms = {}
for f in glob.glob(os.path.join(out, 't*_s*.json')):
    t, s = os.path.basename(f)[1:-5].split('_s')
    try:
        ms[(int(t), int(s))] = json.load(open(f))
    except Exception:
        pass

def won(m, v5):
    return m.get('winning_team') == v5

def z(p, p0, n):
    return (p - p0) / math.sqrt(max(1e-9, p0 * (1 - p0) / n))

n_all = len(ms); w_all = sum(won(m, t) for (t, _), m in ms.items())
p0 = w_all / n_all
print(f'{n_all} matches, v5 wins {w_all} ({p0:.3f})\n')

print('v5 side')
for t in (0, 1):
    xs = [won(m, t) for (tt, _), m in ms.items() if tt == t]
    print(f'  team {t}: {sum(xs)}/{len(xs)} = {sum(xs)/len(xs):.3f}  z={z(sum(xs)/len(xs), p0, len(xs)):+.1f}')

seeds = sorted({s for _, s in ms if (0, s) in ms and (1, s) in ms})
both_lose = sum(not won(ms[(0, s)], 0) and not won(ms[(1, s)], 1) for s in seeds)
l0 = sum(not won(ms[(0, s)], 0) for s in seeds) / len(seeds)
l1 = sum(not won(ms[(1, s)], 1) for s in seeds) / len(seeds)
print(f'\nseed pairs {len(seeds)}: v5 lost both sides {both_lose}, independent expectation {l0 * l1 * len(seeds):.1f}')

def lineup(m, team):
    sh = sorted((s for s in m['ships'] if s['team_id'] == team), key=lambda s: s['spawn_position'])
    return sh

print('\nlineup class string by slot 0..11 (team 0 view), losses only, side=v5 team')
for (t, s), m in sorted(ms.items(), key=lambda kv: (kv[0][1], kv[0][0])):
    if won(m, t):
        continue
    ln = ''.join(x['ship_class'][0] for x in lineup(m, 0))
    other = '  (other side also lost)' if (1 - t, s) in ms and not won(ms[(1 - t, s)], 1 - t) else ''
    print(f'  s{s:<4} v5=t{t} {ln}  {m["win_reason"]:<11}{other}')

def cell_table(title, key):
    acc = defaultdict(lambda: [0, 0])
    for (t, s), m in ms.items():
        for k in {key(t, x, m) for x in lineup(m, 0)}:
            acc[k][0] += 1; acc[k][1] += won(m, t)
    rows = [(k, n, w / n) for k, (n, w) in acc.items() if n >= MIN_N]
    rows.sort(key=lambda r: z(r[2], p0, r[1]))
    print(f'\n{title} (n>={MIN_N}, worst first, |z|>=2 marked)')
    for k, n, p in rows:
        zz = z(p, p0, n)
        print(f'  {str(k):<34} n={n:<4} win={p:.3f} z={zz:+.1f}{"  *" if abs(zz) >= 2 else ""}')

cell_table('win rate by v5 side x hull x flank (flank of team 0 line)',
           lambda t, x, m: (f't{t}', SHORT.get(x['ship_name'], x['ship_name']), flank(x['spawn_position'], x['team_size'])))
cell_table('win rate by v5 side x BB count per flank',
           lambda t, x, m: (f't{t}', flank(x['spawn_position'], x['team_size']),
                            sum(1 for y in lineup(m, 0) if y['ship_class'] == 'BB' and flank(y['spawn_position'], y['team_size']) == flank(x['spawn_position'], x['team_size'])), 'BB'))
cell_table('win rate by v5 side x DD flank set',
           lambda t, x, m: (f't{t}', 'DD@' + ''.join(sorted(flank(y['spawn_position'], y['team_size']) for y in lineup(m, 0) if y['ship_class'] == 'DD'))))

# Same seed, same team side, same slot: v5 ship vs the v4 ship that held that spot with sides swapped.
print('\nper ship at the same map spot, v5 minus v4 (same seed, same team, same slot)')
acc = defaultdict(lambda: [0, 0.0, 0.0, 0, 0])
for (t, s), m in ms.items():
    o = ms.get((1 - t, s))
    if o is None:
        continue
    for x in m['ships']:
        if x['team_id'] != t:
            continue
        y = next(y for y in o['ships'] if y['team_id'] == t and y['spawn_position'] == x['spawn_position'])
        k = (f'team{t}', SHORT.get(x['ship_name'], x['ship_name']), flank(x['spawn_position'], x['team_size']))
        a = acc[k]; a[0] += 1; a[1] += dealt(x) - dealt(y); a[2] += (dealt(x) - dealt(y)) ** 2; a[3] += x['alive']; a[4] += y['alive']
rows = []
for k, (n, sd, sd2, a5, a4) in acc.items():
    mean = sd / n; se = math.sqrt(max(0.0, sd2 / n - mean * mean) / n)
    rows.append((mean / max(se, 1e-9), k, n, mean, se, a5 / n, a4 / n))
rows.sort()
for zz, k, n, mean, se, a5, a4 in rows:
    print(f'  {str(k):<30} n={n:<4} dealt {mean/1000:+6.1f}k ±{se/1000:4.1f}  alive v5 {a5:.2f} v4 {a4:.2f}{"  *" if abs(zz) >= 2 else ""}')
