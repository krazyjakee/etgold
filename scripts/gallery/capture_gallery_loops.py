#!/usr/bin/env python3
"""Capture synchronized 1080p stacked MP4 comparison loops + frame-0 WebP placeholders
for the ETGold website gallery (`scripts/gallery/viewpoints.tsv`).

For each viewpoint:
  1. Records a short empty-map `.dm_84` demo from a local `etlded.x86_64` server
     (so server-backed scripted map entities like tanks, radar dishes, doors, and
     flags are present) using `etl.x86_64` under `xvfb-run`.
  2. Replays that exact `.dm_84` demo at 1920x1080 @ 30fps in both:
       - Stock ET:Legacy (`etl.x86_64`, `video-pipe`)
       - ETGold (`etgold-client`, `+democlip`, with optional HD texture pack)
  3. Trims warmup/weather-settle lead-in, stacks ETGold (top) over ET:Legacy (bottom)
     into a 1920x2160 frame-locked stream, applies a frame-0-sharp seamless loop
     crossfade (6.0s output = 180 frames @ 30fps, 0.8s tail-to-head blend), and
     encodes a silent web-optimized H.264 MP4 (`<id>-compare.mp4`).
  4. Extracts frame 0 (top = ETGold, bottom = ET:Legacy) as PNGs and runs
     `scripts/gallery/build_gallery_assets.py` to generate WebP placeholders,
     thumbnails, `gallery.json`, and `review_sheet.png`.
  5. Optionally copies `*.webp`, `*.mp4`, and `gallery.json` into `--site-dir`
     and stamps content hashes via `scripts/gallery/stamp_site_hashes.py`.

Usage:
  python3 scripts/gallery/capture_gallery_loops.py \\
      --hd-pack ~/.etgold/etgold-packs/etgold-hd/installed/z_etgold_hd_v1.pk3 \\
      --out target/gallery-loops \\
      --site-dir <gh-pages-worktree>
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT_DIR = Path(__file__).resolve().parents[2]
DEFAULT_VIEWPOINTS = ROOT_DIR / "scripts" / "gallery" / "viewpoints.tsv"
BUILDER_SCRIPT = ROOT_DIR / "scripts" / "gallery" / "build_gallery_assets.py"
STAMPER_SCRIPT = ROOT_DIR / "scripts" / "gallery" / "stamp_site_hashes.py"
WEATHER_MAPS = {"radar", "fueldump", "railgun"}


def die(msg: str) -> None:
    print(f"ERROR: {msg}", file=sys.stderr)
    raise SystemExit(1)


def stop_proc(proc: subprocess.Popen[bytes] | None) -> None:
    if proc is None or proc.poll() is not None:
        return
    try:
        proc.send_signal(signal.SIGTERM)
        proc.wait(timeout=8)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=5)
    except OSError:
        pass


def resolve_etgold_bin(explicit: Path | None) -> Path:
    if explicit is not None:
        if not explicit.is_file():
            die(f"--bin not found: {explicit}")
        return explicit.resolve()

    candidates: list[Path] = []
    cargo_target = os.environ.get("CARGO_TARGET_DIR")
    if cargo_target:
        candidates.append(Path(cargo_target) / "release" / "etgold-client")
    try:
        meta = subprocess.check_output(
            ["cargo", "metadata", "--format-version", "1", "--no-deps"],
            cwd=str(ROOT_DIR),
            stderr=subprocess.DEVNULL,
            text=True,
        )
        tdir = json.loads(meta).get("target_directory")
        if tdir:
            candidates.append(Path(tdir) / "release" / "etgold-client")
    except Exception:
        pass
    candidates.append(ROOT_DIR / "target" / "release" / "etgold-client")

    for cand in candidates:
        if cand.is_file() and os.access(cand, os.X_OK):
            return cand.resolve()
    die(
        "release etgold-client binary not found; build it with "
        "`cargo build --release -p etgold-client --bin etgold-client` or pass --bin"
    )
    raise AssertionError("unreachable")


def load_viewpoints(path: Path, only: set[str] | None) -> list[dict[str, object]]:
    rows: list[dict[str, object]] = []
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        cols = raw.split("\t")
        if len(cols) < 9:
            die(f"malformed viewpoints row: {raw!r}")
        shot_id, map_name, title, caption, source, cam_pos, cam_look, pitch, yaw = [
            c.strip() for c in cols[:9]
        ]
        if only and shot_id not in only:
            continue
        px, py, pz = [float(v.strip()) for v in cam_pos.split(",")]
        rows.append(
            {
                "id": shot_id,
                "map": map_name,
                "title": title,
                "caption": caption,
                "source": source,
                "pos": (px, py, pz),
                "pitch": float(pitch),
                "yaw": float(yaw),
            }
        )
    if not rows:
        die("no viewpoints matched")
    return rows


def find_libstdcpp() -> str:
    try:
        out = subprocess.check_output(["ldconfig", "-p"], text=True, stderr=subprocess.DEVNULL)
        for line in out.splitlines():
            if "libstdc++.so.6" in line and "x86-64" in line and "=>" in line:
                return line.split("=>", 1)[1].strip()
    except Exception:
        pass
    return ""


def record_demo(
    vp: dict[str, object],
    et_dir: Path,
    mod: str,
    port: int,
    demo_dir: Path,
    log_dir: Path,
    record_frames: int,
) -> Path:
    shot_id = str(vp["id"])
    map_name = str(vp["map"])
    px, py, pz = vp["pos"]  # type: ignore[misc]
    pitch = float(vp["pitch"])
    yaw = float(vp["yaw"])

    etl_bin = et_dir / "etl.x86_64"
    etlded_bin = et_dir / "etlded.x86_64"
    out_demo = demo_dir / f"gallery_{shot_id}.dm_84"
    sv_log = log_dir / f"rec_{shot_id}_etlded.log"
    cl_log = log_dir / f"rec_{shot_id}_etl.log"

    tmp = Path(tempfile.mkdtemp(prefix=f"etg-galrec-{shot_id}-"))
    sv_proc: subprocess.Popen[bytes] | None = None
    try:
        (tmp / "sv" / mod).mkdir(parents=True, exist_ok=True)
        (tmp / "cl" / mod).mkdir(parents=True, exist_ok=True)

        (tmp / "sv" / mod / "server.cfg").write_text(
            "set g_gametype 2\n"
            "set sv_pure 0\n"
            "set sv_maxclients 8\n"
            "set g_doWarmup 0\n"
            "set g_warmup 0\n"
            "set timelimit 30\n"
            "set omnibot_enable 0\n",
            encoding="utf-8",
        )

        # Wait ~250 frames (~2s at 125fps) for map load, position camera, settle briefly, then record.
        (tmp / "cl" / mod / "record_shot.cfg").write_text(
            "set r_fullscreen 0\n"
            "set r_noborder 1\n"
            "set r_mode -1\n"
            "set r_customwidth 640\n"
            "set r_customheight 480\n"
            "set com_maxfps 125\n"
            "set in_mouse 0\n"
            "set in_nograb 1\n"
            "set sensitivity 0\n"
            "set s_volume 0\n"
            "set cg_fov 90\n"
            "set cg_draw2D 0\n"
            "set cg_drawGun 0\n"
            "set cg_drawCrosshair 0\n"
            "set cg_drawFPS 0\n"
            "set con_notifytime 0\n"
            "set con_numNotifies 0\n"
            "set cl_autorecord 0\n"
            "wait 250\n"
            f"setviewpos {px:.1f} {py:.1f} {pz:.1f} {pitch:.1f} {yaw:.1f} 0 1\n"
            "wait 100\n"
            f"record gallery_{shot_id}\n"
            f"wait {record_frames}\n"
            "stoprecord\n"
            "wait 30\n"
            "quit\n",
            encoding="utf-8",
        )

        sv_env = os.environ.copy()
        stdcpp = find_libstdcpp()
        if stdcpp:
            sv_env["LD_PRELOAD"] = f"{stdcpp}:{sv_env['LD_PRELOAD']}" if sv_env.get("LD_PRELOAD") else stdcpp

        sv_cmd = [
            str(etlded_bin),
            "+set", "fs_basepath", str(et_dir),
            "+set", "fs_homepath", str(tmp / "sv"),
            "+set", "fs_game", mod,
            "+set", "net_ip", "127.0.0.1",
            "+set", "net_port", str(port),
            "+exec", "server.cfg",
            "+devmap", map_name,
        ]
        print(f"==> [{shot_id}] Recording empty-map demo on {map_name} (port {port})...", flush=True)
        with open(sv_log, "wb") as sv_lf:
            sv_proc = subprocess.Popen(
                sv_cmd,
                stdin=subprocess.PIPE,
                stdout=sv_lf,
                stderr=subprocess.STDOUT,
                env=sv_env,
            )
            # Wait for server map initialization.
            deadline = time.time() + 15.0
            while time.time() < deadline:
                if sv_proc.poll() is not None:
                    die(f"etlded exited early for {shot_id}; see {sv_log}")
                if sv_log.exists() and "Game Initialization completed" in sv_log.read_text(
                    encoding="utf-8", errors="ignore"
                ):
                    break
                time.sleep(0.3)
            time.sleep(1.0)

            cl_cmd = [
                "xvfb-run", "-a", "-s", "-screen 0 640x480x24",
                str(etl_bin),
                "+set", "fs_basepath", str(et_dir),
                "+set", "fs_homepath", str(tmp / "cl"),
                "+set", "fs_game", mod,
                "+set", "com_introplayed", "1",
                "+set", "r_fullscreen", "0",
                "+set", "in_mouse", "0",
                "+set", "in_nograb", "1",
                "+set", "com_maxfps", "125",
                "+set", "s_volume", "0",
                "+connect", f"127.0.0.1:{port}",
                "+exec", "record_shot.cfg",
            ]
            t0 = time.time()
            with open(cl_log, "wb") as cl_lf:
                subprocess.run(cl_cmd, stdout=cl_lf, stderr=subprocess.STDOUT, timeout=180)

        found = list((tmp / "cl").rglob(f"gallery_{shot_id}*.dm_84"))
        if not found:
            die(f"no .dm_84 demo written for {shot_id}; see {cl_log} and {sv_log}")
        src_demo = max(found, key=lambda p: p.stat().st_size)
        if src_demo.stat().st_size < 4096:
            die(f"recorded demo too small ({src_demo.stat().st_size} B) for {shot_id}; see {cl_log}")
        demo_dir.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src_demo, out_demo)
        print(
            f"    Recorded {out_demo.name} ({out_demo.stat().st_size // 1024} KB) "
            f"in {time.time() - t0:.1f}s",
            flush=True,
        )
        return out_demo
    finally:
        stop_proc(sv_proc)
        shutil.rmtree(tmp, ignore_errors=True)


def render_etlegacy(
    vp: dict[str, object],
    demo_path: Path,
    et_dir: Path,
    mod: str,
    width: int,
    height: int,
    fps: int,
    out_dir: Path,
    log_dir: Path,
) -> Path:
    shot_id = str(vp["id"])
    map_name = str(vp["map"])
    out_mp4 = out_dir / f"{shot_id}_etlegacy.mp4"
    log_path = log_dir / f"ren_{shot_id}_etlegacy.log"
    etl_bin = et_dir / "etl.x86_64"

    tmp = Path(tempfile.mkdtemp(prefix=f"etg-ren-etl-{shot_id}-"))
    try:
        (tmp / mod / "demos").mkdir(parents=True, exist_ok=True)
        shutil.copy2(demo_path, tmp / mod / "demos" / demo_path.name)
        demo_stem = demo_path.stem
        clip_name = f"{shot_id}_etl"

        # ET:Legacy runs autoexec_<map>.cfg twice during CG_Init; one-shot vstr + wait 10
        # starts video-pipe right after CA_ACTIVE begins.
        (tmp / mod / f"autoexec_{map_name}.cfg").write_text(
            "set cg_fov 90\n"
            "set cg_draw2D 0\n"
            "set cg_drawGun 0\n"
            "set cg_drawCrosshair 0\n"
            "set cg_drawFPS 0\n"
            "set cg_drawSpectatorNames 0\n"
            "set cg_specHelp 0\n"
            "set con_notifytime 0\n"
            "set con_numNotifies 0\n"
            "vstr vid_step\n",
            encoding="utf-8",
        )

        pipe_fmt = "-preset fast -crf 14 -vcodec libx264 -pix_fmt yuv420p -an"
        cmd = [
            str(etl_bin),
            "+set", "fs_basepath", str(et_dir),
            "+set", "fs_homepath", str(tmp),
            "+set", "fs_game", mod,
            "+set", "com_introplayed", "1",
            "+set", "r_fullscreen", "0",
            "+set", "r_noborder", "1",
            "+set", "r_mode", "-1",
            "+set", "r_customwidth", str(width),
            "+set", "r_customheight", str(height),
            "+set", "in_mouse", "0",
            "+set", "in_nograb", "1",
            "+set", "r_gamma", "1.3",
            "+set", "r_intensity", "1",
            "+set", "r_mapOverBrightBits", "2",
            "+set", "r_overBrightBits", "0",
            "+set", "s_volume", "0",
            "+set", "cl_aviFrameRate", str(fps),
            "+set", "cl_aviPipeExtension", "mp4",
            "+set", "cl_aviPipeFormat", pipe_fmt,
            "+set", "vid_go", f"wait 10; video-pipe {clip_name}",
            "+set", "vid_step", "set vid_step vstr vid_go",
            "+set", "nextdemo", "quit",
            "+demo", demo_stem,
        ]
        print(f"==> [{shot_id}] Rendering ET:Legacy ({width}x{height} @ {fps}fps)...", flush=True)
        t0 = time.time()
        with open(log_path, "wb") as lf:
            p = subprocess.run(cmd, stdout=lf, stderr=subprocess.STDOUT, timeout=180)
        mp4 = tmp / mod / "videos" / f"{clip_name}.mp4"
        if not mp4.exists() or mp4.stat().st_size < 50_000:
            die(f"ET:Legacy render failed for {shot_id} (rc={p.returncode}); see {log_path}")
        out_dir.mkdir(parents=True, exist_ok=True)
        shutil.copy2(mp4, out_mp4)
        print(
            f"    Wrote {out_mp4.name} ({out_mp4.stat().st_size // 1024} KB) "
            f"in {time.time() - t0:.1f}s",
            flush=True,
        )
        return out_mp4
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def render_etgold(
    vp: dict[str, object],
    demo_path: Path,
    etgold_bin: Path,
    et_dir: Path,
    mod: str,
    preset: str,
    hd_pack: Path | None,
    width: int,
    height: int,
    fps: int,
    start_sec: float,
    len_sec: float,
    out_dir: Path,
    log_dir: Path,
) -> Path:
    shot_id = str(vp["id"])
    out_mp4 = out_dir / f"{shot_id}_etgold.mp4"
    log_path = log_dir / f"ren_{shot_id}_etgold.log"

    tmp = Path(tempfile.mkdtemp(prefix=f"etg-ren-etg-{shot_id}-"))
    try:
        (tmp / mod / "demos").mkdir(parents=True, exist_ok=True)
        shutil.copy2(demo_path, tmp / mod / "demos" / demo_path.name)

        env = os.environ.copy()
        if hd_pack is not None:
            pk3 = hd_pack
            if pk3.is_dir():
                found = sorted(pk3.rglob("*.pk3"))
                if not found:
                    die(f"no .pk3 found in --hd-pack dir: {hd_pack}")
                pk3 = found[0]
            if not pk3.is_file():
                die(f"HD pack .pk3 not found: {pk3}")
            hd_dir = tmp / "etgold-packs" / "etgold-hd" / "installed"
            hd_dir.mkdir(parents=True, exist_ok=True)
            (hd_dir / "z_etgold_hd_v1.pk3").symlink_to(pk3.resolve())
            (tmp / "etgold-packs" / "etgold-hd" / "enabled").touch()
            env["ETGOLD_HD_PACK_BYTES"] = str(pk3.stat().st_size)

        demo_stem = demo_path.stem
        clip_name = f"{shot_id}_etgold"
        pipe_fmt = "-preset fast -crf 14 -vcodec libx264 -pix_fmt yuv420p -codec:a aac -b:a 192k"

        cmd = [
            str(etgold_bin),
            "--et-dir", str(et_dir),
            "--preset", preset,
            "--width", str(width),
            "--height", str(height),
            "+set", "fs_homepath", str(tmp),
            "+set", "fs_game", mod,
            "+set", "cl_profile", f"gallery_{shot_id}",
            "+set", "com_introplayed", "1",
            "+set", "cg_fov", "90",
            "+set", "cg_draw2D", "0",
            "+set", "cg_drawGun", "0",
            "+set", "cg_drawCrosshair", "0",
            "+set", "cg_drawFPS", "0",
            "+set", "cg_specHelp", "0",
            "+set", "cg_drawSpectatorNames", "0",
            "+set", "cg_drawObjectiveMarkers", "0",
            "+set", "demo_drawTimeline", "0",
            "+set", "con_notifytime", "0",
            "+set", "con_numNotifies", "0",
            "+set", "s_volume", "0",
            "+set", "cl_aviFrameRate", str(fps),
            "+set", "cl_aviPipeExtension", "mp4",
            "+set", "cl_aviPipeFormat", pipe_fmt,
            "+democlip", demo_stem, f"{start_sec:.2f}", f"{len_sec:.2f}", clip_name, str(fps),
        ]
        print(f"==> [{shot_id}] Rendering ETGold ({preset}, {width}x{height} @ {fps}fps)...", flush=True)
        t0 = time.time()
        with open(log_path, "wb") as lf:
            proc = subprocess.Popen(cmd, stdout=lf, stderr=subprocess.STDOUT, env=env)
            vid_dir = tmp / mod / "videos"
            target = vid_dir / f"{clip_name}.mp4"
            tmpf = vid_dir / f"{clip_name}.tmp.mp4"
            ok = False
            while time.time() - t0 < 240:
                if target.exists() and not tmpf.exists():
                    s1 = target.stat().st_size
                    time.sleep(1.2)
                    if target.exists() and target.stat().st_size == s1 and s1 > 50_000:
                        ok = True
                        break
                if proc.poll() is not None:
                    ok = target.exists() and target.stat().st_size > 50_000
                    break
                time.sleep(0.5)
            stop_proc(proc)
        if not ok:
            die(f"ETGold render failed for {shot_id}; see {log_path}")
        if hd_pack is not None:
            log_text = re.sub(
                r"\x1b\[[0-9;]*m",
                "",
                log_path.read_text(encoding="utf-8", errors="ignore"),
            )
            if "hd_textures=Some(Active)" not in log_text:
                die(f"HD pack did not activate (hd_textures!=Some(Active)); see {log_path}")
        out_dir.mkdir(parents=True, exist_ok=True)
        shutil.copy2(target, out_mp4)
        print(
            f"    Wrote {out_mp4.name} ({out_mp4.stat().st_size // 1024} KB) "
            f"in {time.time() - t0:.1f}s",
            flush=True,
        )
        return out_mp4
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def probe_frame_count(path: Path) -> int:
    out = subprocess.check_output(
        [
            "ffprobe",
            "-v", "error",
            "-select_streams", "v:0",
            "-count_packets",
            "-show_entries", "stream=nb_read_packets",
            "-of", "csv=p=0",
            str(path),
        ],
        text=True,
    ).strip()
    return int(out)


def build_stacked_loop(
    shot_id: str,
    map_name: str,
    etgold_mp4: Path,
    etlegacy_mp4: Path,
    width: int,
    height: int,
    fps: int,
    loop_secs: float,
    fade_secs: float,
    settle_secs: float,
    weather_settle_secs: float,
    crf: int,
    max_mb: float,
    videos_dir: Path,
    raw_etgold_dir: Path,
    raw_etlegacy_dir: Path,
) -> Path:
    n_out = round(loop_secs * fps)
    n_fade = round(fade_secs * fps)
    n_need = n_out + n_fade

    etg_frames = probe_frame_count(etgold_mp4)
    etl_frames = probe_frame_count(etlegacy_mp4)

    desired_skip = round((weather_settle_secs if map_name in WEATHER_MAPS else settle_secs) * fps)
    max_skip = max(0, min(etg_frames, etl_frames) - n_need)
    skip = min(desired_skip, max_skip)
    if min(etg_frames, etl_frames) < n_need:
        die(
            f"{shot_id}: rendered clips too short (etgold={etg_frames}, etlegacy={etl_frames}, "
            f"need >= {n_need})"
        )

    # Frame-0-sharp seamless loop crossfade:
    #   src[0..n_fade-1]          -> head
    #   src[n_fade..n_out-1]      -> body (starts with pure unblended src[n_fade] = frame 0!)
    #   src[n_out..n_out+n_fade-1]-> tail
    #   blend(tail -> head)       -> seam (linear ramp alpha = (N+1)/(n_fade+1))
    #   concat(body, seam)        -> n_out frames (6.000s), seamless wrap to body[0]
    start_f = skip
    end_f = skip + n_need

    # Note: ffmpeg blend expression variable N is 0-indexed frame number in the blended segment.
    denom = n_fade + 1
    filter_complex = (
        f"[0:v]fps={fps},scale={width}:{height}:flags=lanczos,"
        f"trim=start_frame={start_f}:end_frame={end_f},setpts=PTS-STARTPTS[etg];"
        f"[1:v]fps={fps},scale={width}:{height}:flags=lanczos,"
        f"trim=start_frame={start_f}:end_frame={end_f},setpts=PTS-STARTPTS[etl];"
        f"[etg][etl]vstack=inputs=2,split=3[s_head][s_body][s_tail];"
        f"[s_head]trim=start_frame=0:end_frame={n_fade},setpts=PTS-STARTPTS[head];"
        f"[s_body]trim=start_frame={n_fade}:end_frame={n_out},setpts=PTS-STARTPTS[body];"
        f"[s_tail]trim=start_frame={n_out}:end_frame={n_need},setpts=PTS-STARTPTS[tail];"
        f"[tail][head]blend=all_expr='A*(1-(N+1)/{denom})+B*((N+1)/{denom})',"
        f"setpts=PTS-STARTPTS[seam];"
        f"[body][seam]concat=n=2:v=1:a=0,format=yuv420p[vout]"
    )

    videos_dir.mkdir(parents=True, exist_ok=True)
    out_mp4 = videos_dir / f"{shot_id}-compare.mp4"

    # Encode and gently step CRF up if file exceeds --max-mb budget.
    cur_crf = crf
    while True:
        cmd = [
            "ffmpeg", "-y", "-v", "warning",
            "-i", str(etgold_mp4),
            "-i", str(etlegacy_mp4),
            "-filter_complex", filter_complex,
            "-map", "[vout]",
            "-c:v", "libx264",
            "-profile:v", "high",
            "-level:v", "5.0",
            "-preset", "slow",
            "-crf", str(cur_crf),
            "-g", str(fps),
            "-keyint_min", str(fps),
            "-sc_threshold", "0",
            "-pix_fmt", "yuv420p",
            "-color_range", "tv",
            "-colorspace", "bt709",
            "-color_primaries", "bt709",
            "-color_trc", "bt709",
            "-an",
            "-movflags", "+faststart",
            str(out_mp4),
        ]
        subprocess.run(cmd, check=True)
        size_mb = out_mp4.stat().st_size / (1024 * 1024)
        if max_mb <= 0 or size_mb <= max_mb or cur_crf >= 31:
            break
        cur_crf += 2
        print(
            f"    [{shot_id}] {size_mb:.2f} MB > {max_mb:.1f} MB cap; re-encoding at CRF {cur_crf}...",
            flush=True,
        )

    # Extract Frame 0 top & bottom halves directly from the final MP4 so the WebP placeholders
    # match the first decoded video frame pixel-for-pixel (zero pop on activation).
    raw_etgold_dir.mkdir(parents=True, exist_ok=True)
    raw_etlegacy_dir.mkdir(parents=True, exist_ok=True)
    etg_png = raw_etgold_dir / f"{shot_id}.png"
    etl_png = raw_etlegacy_dir / f"{shot_id}.png"
    subprocess.run(
        [
            "ffmpeg", "-y", "-v", "warning",
            "-i", str(out_mp4),
            "-filter_complex",
            f"[0:v]select=eq(n\\,0),split=2[f0][f1];"
            f"[f0]crop={width}:{height}:0:0[top];"
            f"[f1]crop={width}:{height}:0:{height}[bot]",
            "-map", "[top]", "-frames:v", "1", "-update", "1", str(etg_png),
            "-map", "[bot]", "-frames:v", "1", "-update", "1", str(etl_png),
        ],
        check=True,
    )

    size_mb = out_mp4.stat().st_size / (1024 * 1024)
    print(
        f"    [loop] {out_mp4.name}: {width}x{height * 2} @ {fps}fps, "
        f"{loop_secs:.1f}s ({n_out}f, fade={fade_secs:.1f}s, skip={skip}f), "
        f"CRF {cur_crf}, {size_mb:.2f} MB",
        flush=True,
    )
    return out_mp4


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Capture 1080p stacked comparison MP4 loops + WebP placeholders for the ETGold website."
    )
    parser.add_argument("--viewpoints", type=Path, default=DEFAULT_VIEWPOINTS)
    parser.add_argument("--only", default="", help="Comma-separated viewpoint IDs (e.g. oasis,radar)")
    parser.add_argument("--out", type=Path, default=ROOT_DIR / "target" / "gallery-loops")
    parser.add_argument("--site-dir", type=Path, default=None, help="Copy finished assets to DIR/assets/gallery/")
    parser.add_argument("--et-dir", type=Path, default=Path(os.environ.get("ETGOLD_ET_DIR", str(Path.home() / "etlegacy"))))
    parser.add_argument("--bin", type=Path, default=None, help="Path to etgold-client release binary")
    parser.add_argument("--mod", default="legacy")
    parser.add_argument("--preset", default="etgold")
    parser.add_argument(
        "--hd-pack",
        type=Path,
        default=Path.home() / ".etgold" / "etgold-packs" / "etgold-hd" / "installed" / "z_etgold_hd_v1.pk3",
    )
    parser.add_argument("--no-hd-pack", action="store_true")
    parser.add_argument("--width", type=int, default=1920)
    parser.add_argument("--height", type=int, default=1080)
    parser.add_argument("--fps", type=int, default=30)
    parser.add_argument("--duration", type=float, default=6.0, help="Final loop duration in seconds")
    parser.add_argument("--crossfade", type=float, default=0.8, help="Seamless loop tail-to-head crossfade in seconds")
    parser.add_argument("--settle-secs", type=float, default=5.5, help="Lead-in frames trimmed on clear maps")
    parser.add_argument("--weather-settle-secs", type=float, default=6.0, help="Lead-in frames trimmed on weather maps")
    parser.add_argument("--crf", type=int, default=24, help="Starting H.264 CRF")
    parser.add_argument("--max-mb", type=float, default=6.5, help="Soft per-video MB cap (0 disables)")
    parser.add_argument("--webp-quality", type=int, default=86)
    parser.add_argument("--thumb-width", type=int, default=640)
    parser.add_argument("--port-base", type=int, default=27981)
    parser.add_argument("--skip-record", action="store_true", help="Reuse existing demos in --out/demos")
    parser.add_argument("--record-only", action="store_true", help="Record .dm_84 demos and exit")
    parser.add_argument("--skip-render", action="store_true", help="Reuse existing renders in --out/renders")
    args = parser.parse_args()

    only = {s.strip() for s in args.only.split(",") if s.strip()} or None
    viewpoints = load_viewpoints(args.viewpoints, only)

    et_dir = args.et_dir.expanduser().resolve()
    if not (et_dir / "etmain" / "pak0.pk3").is_file():
        die(f"pak0.pk3 not found under {et_dir / 'etmain'}")
    if not args.skip_record and not (et_dir / "etlded.x86_64").is_file():
        die(f"etlded.x86_64 not found at {et_dir / 'etlded.x86_64'}")
    if (not args.skip_record or not args.skip_render) and not (et_dir / "etl.x86_64").is_file():
        die(f"etl.x86_64 not found at {et_dir / 'etl.x86_64'}")

    etgold_bin: Path | None = None
    if not args.skip_render and not args.record_only:
        etgold_bin = resolve_etgold_bin(args.bin)
        print(f"==> Using etgold-client: {etgold_bin}", flush=True)

    hd_pack: Path | None = None
    if not args.no_hd_pack and args.hd_pack.expanduser().exists():
        hd_pack = args.hd_pack.expanduser().resolve()
        print(f"==> Mounting HD pack:    {hd_pack}", flush=True)

    out_root = args.out.resolve()
    demo_dir = out_root / "demos"
    render_dir = out_root / "renders"
    videos_dir = out_root / "videos"
    raw_etg_dir = out_root / "raw" / "etgold"
    raw_etl_dir = out_root / "raw" / "etlegacy"
    web_dir = out_root / "web"
    log_dir = out_root / "logs"
    for d in (demo_dir, render_dir, videos_dir, raw_etg_dir, raw_etl_dir, web_dir, log_dir):
        d.mkdir(parents=True, exist_ok=True)

    # Record enough demo duration at 125fps to cover 5-6s settle + loop + crossfade + safety margin.
    render_len = max(args.settle_secs, args.weather_settle_secs) + args.duration + args.crossfade + 1.5
    record_frames = int((render_len + 3.0) * 125)

    for idx, vp in enumerate(viewpoints):
        shot_id = str(vp["id"])
        map_name = str(vp["map"])
        demo_path = demo_dir / f"gallery_{shot_id}.dm_84"
        if not args.skip_record or not demo_path.is_file():
            demo_path = record_demo(
                vp=vp,
                et_dir=et_dir,
                mod=args.mod,
                port=args.port_base + idx,
                demo_dir=demo_dir,
                log_dir=log_dir,
                record_frames=record_frames,
            )

        if args.record_only:
            continue

        etl_mp4 = render_dir / f"{shot_id}_etlegacy.mp4"
        etg_mp4 = render_dir / f"{shot_id}_etgold.mp4"
        if not args.skip_render or not etl_mp4.is_file():
            etl_mp4 = render_etlegacy(
                vp=vp,
                demo_path=demo_path,
                et_dir=et_dir,
                mod=args.mod,
                width=args.width,
                height=args.height,
                fps=args.fps,
                out_dir=render_dir,
                log_dir=log_dir,
            )
        if not args.skip_render or not etg_mp4.is_file():
            assert etgold_bin is not None
            etg_mp4 = render_etgold(
                vp=vp,
                demo_path=demo_path,
                etgold_bin=etgold_bin,
                et_dir=et_dir,
                mod=args.mod,
                preset=args.preset,
                hd_pack=hd_pack,
                width=args.width,
                height=args.height,
                fps=args.fps,
                start_sec=0.35,
                len_sec=render_len,
                out_dir=render_dir,
                log_dir=log_dir,
            )

        build_stacked_loop(
            shot_id=shot_id,
            map_name=map_name,
            etgold_mp4=etg_mp4,
            etlegacy_mp4=etl_mp4,
            width=args.width,
            height=args.height,
            fps=args.fps,
            loop_secs=args.duration,
            fade_secs=args.crossfade,
            settle_secs=args.settle_secs,
            weather_settle_secs=args.weather_settle_secs,
            crf=args.crf,
            max_mb=args.max_mb,
            videos_dir=videos_dir,
            raw_etgold_dir=raw_etg_dir,
            raw_etlegacy_dir=raw_etl_dir,
        )

    if args.record_only:
        print(f"\nPASS: Recorded {len(viewpoints)} demo(s) in {demo_dir}")
        return 0

    # Write capture_config.json for build_gallery_assets.py review sheet & manifest.
    capture_cfg = {
        "captureMode": "server",
        "primaryPreset": args.preset,
        "presets": [args.preset],
        "width": args.width,
        "height": args.height,
        "fps": args.fps,
        "loopDurationSecs": args.duration,
        "loopCrossfadeSecs": args.crossfade,
        "videoLayout": "stacked-vertical",
        "fov": 90.0,
        "etlegacyMod": args.mod,
        "settleSecs": args.settle_secs,
        "weatherSettleSecs": args.weather_settle_secs,
        "weatherMaps": sorted(WEATHER_MAPS),
        "hdPack": {
            "enabled": hd_pack is not None,
            "name": hd_pack.name if hd_pack else None,
            "bytes": hd_pack.stat().st_size if hd_pack and hd_pack.is_file() else 0,
            "mountedStatus": "Active" if hd_pack else "Disabled",
        },
        "pbrSidecars": {"enabled": False, "files": 0},
        "visualLab": {"enabled": False, "flags": {}},
        "extraCvars": {},
    }
    cfg_path = out_root / "capture_config.json"
    cfg_path.write_text(json.dumps(capture_cfg, indent=2) + "\n", encoding="utf-8")

    build_cmd = [
        sys.executable,
        str(BUILDER_SCRIPT),
        "--viewpoints", str(args.viewpoints),
        "--etgold-dir", str(raw_etg_dir),
        "--etlegacy-dir", str(raw_etl_dir),
        "--videos-dir", str(videos_dir),
        "--out-dir", str(web_dir),
        "--preset", args.preset,
        "--capture-config", str(cfg_path),
        "--full-width", str(args.width),
        "--full-height", str(args.height),
        "--thumb-width", str(args.thumb_width),
        "--quality", str(args.webp_quality),
        "--review-sheet", str(out_root / "review_sheet.png"),
    ]
    if args.only:
        build_cmd += ["--only", args.only]
    subprocess.run(build_cmd, check=True)

    if args.site_dir is not None:
        site_dir = args.site_dir.resolve()
        dest = site_dir / "assets" / "gallery"
        dest.mkdir(parents=True, exist_ok=True)
        if not args.only:
            for old in list(dest.glob("*.webp")) + list(dest.glob("*.mp4")):
                old.unlink()
        for src in list(web_dir.glob("*.webp")) + list(web_dir.glob("*.mp4")) + [web_dir / "gallery.json"]:
            if src.is_file():
                shutil.copy2(src, dest / src.name)
        if (site_dir / "index.html").is_file() and STAMPER_SCRIPT.is_file():
            subprocess.run([sys.executable, str(STAMPER_SCRIPT), str(site_dir)], check=True)

    print(f"\nPASS: Gallery loops ready in {web_dir} (review sheet: {out_root / 'review_sheet.png'})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
