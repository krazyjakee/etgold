#!/usr/bin/env bash
# Reproducible ETGold 10x performance benchmark suite (startup, map load, pipelines, CPU, GPU, RSS).
#
# Usage:
#   scripts/perf_suite.sh run <out_dir> [--bin <etgold-client>] [--et-dir <dir>] [--demo <demo.dm_84>] [--xvfb]
#   scripts/perf_suite.sh diff <baseline_dir> <candidate_dir>
#
# Always uses an isolated temporary `fs_homepath` (never touches ~/.etgold).
set -euo pipefail

die() { echo "error: $*" >&2; exit 1; }

cmd="${1:-}"
shift || true

run_client() {
  local label="$1"; shift
  local home="$1"; shift
  local cpuset="$1"; shift
  local out_json="$OUT_DIR/${label}.json"
  local out_log="$OUT_DIR/${label}.log"

  local prefix=()
  if [[ -n "$cpuset" ]] && command -v taskset >/dev/null 2>&1; then
    prefix+=(taskset -c "$cpuset")
  fi
  if [[ "$USE_XVFB" == "1" ]]; then
    prefix+=(xvfb-run -a -s "-screen 0 ${WIDTH}x${HEIGHT}x24")
  fi

  echo "==> [$label] cpus=${cpuset:-all} ${WIDTH}x${HEIGHT}"
  RUST_LOG=info NO_COLOR=1 ETGOLD_NO_UPDATE=1 timeout -k 5 300 \
    "${prefix[@]}" "$BIN" \
    --et-dir "$ET_DIR" \
    --width "$WIDTH" --height "$HEIGHT" \
    --benchmark-out "$out_json" \
    +set fs_homepath "$home" \
    +set s_volume 0 \
    +set cl_profile perfsuite \
    "$@" >"$out_log" 2>&1 || echo "WARN: $label exited non-zero ($?)" >&2
}

cmd_run() {
  [[ $# -ge 1 ]] || die "usage: $0 run <out_dir> [--bin PATH] [--et-dir DIR] [--demo FILE] [--xvfb]"
  OUT_DIR="$1"; shift
  BIN="${ETGOLD_BIN:-target/release/etgold-client}"
  ET_DIR="${ETGOLD_ET_DIR:-$HOME/etlegacy}"
  DEMO=""
  USE_XVFB="0"
  FRAMES="${ETGOLD_PERF_FRAMES:-600}"
  WIDTH="${ETGOLD_PERF_WIDTH:-1280}"
  HEIGHT="${ETGOLD_PERF_HEIGHT:-720}"

  while [[ $# -gt 0 ]]; do
    case "$1" in
      --bin) BIN="$2"; shift 2 ;;
      --et-dir) ET_DIR="$2"; shift 2 ;;
      --demo) DEMO="$2"; shift 2 ;;
      --xvfb) USE_XVFB="1"; shift ;;
      --frames) FRAMES="$2"; shift 2 ;;
      --width) WIDTH="$2"; shift 2 ;;
      --height) HEIGHT="$2"; shift 2 ;;
      *) die "unknown option: $1" ;;
    esac
  done

  [[ -x "$BIN" ]] || die "client binary not executable: $BIN"
  [[ -f "$ET_DIR/etmain/pak0.pk3" ]] || die "pak0.pk3 not found under $ET_DIR/etmain"
  mkdir -p "$OUT_DIR"

  local work_tmp
  work_tmp="$(mktemp -d -t etgold-perf-XXXXXX)"
  trap 'rm -rf "$work_tmp"' EXIT

  local cpus_2c4t=""
  if command -v lscpu >/dev/null 2>&1; then
    cpus_2c4t="$(lscpu -e=CPU,CORE | awk 'NR>1 && ($2==0 || $2==1){print $1}' | paste -sd, || true)"
  fi

  # S1: Cold startup -> menu (full + 2C/4T)
  run_client "startup_cold_full" "$work_tmp/home_s1_full" "" --benchmark-startup
  if [[ -n "$cpus_2c4t" ]]; then
    run_client "startup_cold_2c4t" "$work_tmp/home_s1_2c4t" "$cpus_2c4t" --benchmark-startup
  fi

  # S2: Oasis (IBSP Day) — cold + warm across tiers & 2C/4T
  local home_warm="$work_tmp/home_warm"
  run_client "oasis_low_classic_cold" "$home_warm" "" --map oasis --hardware-tier low-classic --benchmark-frames "$FRAMES"
  run_client "oasis_low_classic_warm" "$home_warm" "" --map oasis --hardware-tier low-classic --benchmark-frames "$FRAMES"
  run_client "oasis_low_warm" "$home_warm" "" --map oasis --hardware-tier low --benchmark-frames "$FRAMES"
  run_client "oasis_high_warm" "$home_warm" "" --map oasis --hardware-tier high --benchmark-frames "$FRAMES"
  if [[ -n "$cpus_2c4t" ]]; then
    run_client "oasis_low_2c4t" "$home_warm" "$cpus_2c4t" --map oasis --hardware-tier low --benchmark-frames "$FRAMES"
    run_client "oasis_high_2c4t" "$home_warm" "$cpus_2c4t" --map oasis --hardware-tier high --benchmark-frames "$FRAMES"
  fi

  # S3: Gold Rush (IBSP Night) — verifies Low-tier night-bloom gating
  run_client "goldrush_low_warm" "$home_warm" "" --map goldrush --hardware-tier low --benchmark-frames "$FRAMES"
  run_client "goldrush_high_warm" "$home_warm" "" --map goldrush --hardware-tier high --benchmark-frames "$FRAMES"

  # S4: Iron Valley (.egw) if installed
  if [[ -f "$ET_DIR/etmain/ironvalley.pk3" || -d "$ET_DIR/etmain/maps/ironvalley.egw" || -f "maps/ironvalley/ironvalley.egw" ]]; then
    run_client "ironvalley_low_classic_warm" "$home_warm" "" --map ironvalley --hardware-tier low-classic --benchmark-frames "$FRAMES"
    run_client "ironvalley_low_warm" "$home_warm" "" --map ironvalley --hardware-tier low --benchmark-frames "$FRAMES"
    run_client "ironvalley_high_warm" "$home_warm" "" --map ironvalley --hardware-tier high --benchmark-frames "$FRAMES"
    if [[ -n "$cpus_2c4t" ]]; then
      run_client "ironvalley_low_2c4t" "$home_warm" "$cpus_2c4t" --map ironvalley --hardware-tier low --benchmark-frames "$FRAMES"
    fi
  fi

  # S5: Optional 32p timedemo
  if [[ -n "$DEMO" ]]; then
    run_client "timedemo_low_classic" "$home_warm" "" --timedemo "$DEMO" --hardware-tier low-classic --benchmark-frames "$FRAMES"
    run_client "timedemo_low" "$home_warm" "" --timedemo "$DEMO" --hardware-tier low --benchmark-frames "$FRAMES"
    run_client "timedemo_high" "$home_warm" "" --timedemo "$DEMO" --hardware-tier high --benchmark-frames "$FRAMES"
  fi

  echo "Suite complete. Reports written to $OUT_DIR"
}

cmd_diff() {
  [[ $# -eq 2 ]] || die "usage: $0 diff <baseline_dir> <candidate_dir>"
  python3 - "$1" "$2" <<'PYEOF'
import glob, json, os, sys

base_dir, cand_dir = sys.argv[1], sys.argv[2]
base_files = {os.path.basename(p)[:-5]: p for p in glob.glob(os.path.join(base_dir, "*.json"))}
cand_files = {os.path.basename(p)[:-5]: p for p in glob.glob(os.path.join(cand_dir, "*.json"))}
names = sorted(set(base_files) & set(cand_files))
if not names:
    print("No overlapping JSON benchmark reports found.", file=sys.stderr)
    sys.exit(1)

def get(d, *path):
    cur = d
    for k in path:
        if not isinstance(cur, dict) or k not in cur:
            return None
        cur = cur[k]
    return cur

def fmt_delta(b, c, lower_is_better=True):
    if b is None or c is None or b == 0:
        return "n/a"
    pct = ((c - b) / abs(b)) * 100.0
    flag = ""
    if (lower_is_better and pct > 5.0) or ((not lower_is_better) and pct < -5.0):
        flag = " [!]"
    return f"{b:.2f} -> {c:.2f} ({pct:+.1f}%){flag}"

print("| Scenario | Main CPU ms | Render CPU ms (excl present) | Load+Idle ms | Draws (main/shadow) | Peak RSS MiB |")
print("|---|---|---|---|---|---|")
for name in names:
    b = json.load(open(base_files[name]))
    c = json.load(open(cand_files[name]))
    main = fmt_delta(get(b, "cpu_phases", "main_ms"), get(c, "cpu_phases", "main_ms"))
    rcpu = fmt_delta(get(b, "cpu_phases", "render_cpu_excl_present_ms"), get(c, "cpu_phases", "render_cpu_excl_present_ms"))
    ready = fmt_delta(get(b, "lifecycle_ms", "total_to_ready_ms"), get(c, "lifecycle_ms", "total_to_ready_ms"))
    bm, bs = get(b, "workload", "main_view_meshes"), get(b, "workload", "shadow_meshes")
    cm, cs = get(c, "workload", "main_view_meshes"), get(c, "workload", "shadow_meshes")
    draws = f"{bm}/{bs} -> {cm}/{cs}" if bm is not None and cm is not None else "n/a"
    rss = fmt_delta(get(b, "memory", "process_rss_peak_mib"), get(c, "memory", "process_rss_peak_mib"))
    print(f"| {name} | {main} | {rcpu} | {ready} | {draws} | {rss} |")
PYEOF
}

case "$cmd" in
  run) cmd_run "$@" ;;
  diff) cmd_diff "$@" ;;
  *) die "usage: $0 <run|diff> ..." ;;
esac
