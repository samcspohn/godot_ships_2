#!/usr/bin/env bash
# usage: vs.sh <godot> <lineup> <matches> <jobs> <out_dir> [base_port] [first_seed]
# v5 on one team, v4 on the other. Each seed runs twice with sides swapped so spawn/side bias cancels.
# xargs keeps <jobs> matches running, starting the next as each ends. Progress every VS_PROGRESS_S seconds to stderr
# and <out_dir>/progress.txt.
# VS_REPLAY=1: save replays tagged t<team>_s<seed> instead of --no-replay.
# VS_B_ENV=<var>: v5 on both teams, <var> set to the other team's id (arm B, reported as "v4"), e.g. SHIPS_BOT5_COLUMNS_OFF.
set -euo pipefail
GODOT=$1 LINEUP=$2 N=$3 JOBS=$4 OUT=$5 BASE=${6:-32100} SEED0=${7:-0}
EVERY=${VS_PROGRESS_S:-300}
mkdir -p "$OUT"
: > "$OUT/.done"
start=$(date +%s)
progress() {
	local d now el eta
	d=$(wc -l < "$OUT/.done"); now=$(date +%s); el=$((now - start))
	if [ "$d" -gt 0 ]; then eta="$(( (N - d) * el / d / 60 )) min"; else eta="?"; fi
	echo "progress: $d/$N ($((100 * d / N))%) done, $((el / 60)) min elapsed, ETA $eta" | tee "$OUT/progress.txt" >&2
}
( while sleep "$EVERY"; do progress; done ) & reporter=$!
trap 'kill $reporter 2>/dev/null || true' EXIT
seq 0 $((N - 1)) | xargs -P "$JOBS" -I{} sh -c '
	i={}; t=$((i % 2)); s=$((i / 2 + '"$SEED0"')); port=$(('"$BASE"' + i))
	if [ -n "${VS_B_ENV:-}" ]; then export SHIPS_BOT5_TEAMS=all "$VS_B_ENV=$((1 - t))"; else export SHIPS_BOT5_TEAMS=$t; fi
	timeout -k 30 1800 "'"$GODOT"'" --headless --path . --fixed-fps 12 --server --port $port \
		--botmatch "'"$LINEUP"'" --seed $s $(if [ -n "${VS_REPLAY:-}" ]; then echo --replay-tag t${t}_s$s; else echo --no-replay; fi) --gun-matrix-cache --point-table-cache --no-live-mods \
		--metrics "'"$OUT"'/t${t}_s$s.json" > "'"$OUT"'/t${t}_s$s.log" 2>&1
	rc=$?
	echo "t${t}_s$s" >> "'"$OUT"'/.done"
	echo "match t${t}_s$s exit $rc $(test -f "'"$OUT"'/t${t}_s$s.json" && echo ok || echo NO-METRICS)"'
progress
python3 tools/botmatch/bot5_vs.py "$OUT" | tee "$OUT/summary.txt"
