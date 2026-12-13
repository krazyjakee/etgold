"""Build Norddal's mono PCM WAV loops and one-shot cues.

Train, bell, steam and clock sounds are sourced from real recordings in
/mnt/assets/SFX (Sonniss GDC royalty-free game audio bundles) when present,
leaving the packaged cues untouched on machines without that mount.
"""

from pathlib import Path
import subprocess
import wave

import numpy as np
from scipy.signal import butter, sosfilt

SAMPLE_RATE = 22050
REAL_RATE = 44100
OUT = Path(__file__).resolve().parents[1] / "src/sound/norddal"
SFX_ROOT = Path("/mnt/assets/SFX")
RNG = np.random.default_rng(19400414)


def clock(seconds):
    return np.arange(round(SAMPLE_RATE * seconds)) / SAMPLE_RATE


def tone(t, freq):
    return np.sin(2 * np.pi * freq * t)


def air(t, cutoff):
    raw = RNG.standard_normal(len(t))
    filt = butter(3, cutoff, fs=SAMPLE_RATE, output="sos")
    noise = sosfilt(filt, raw)
    return noise / noise.std()


def write(name, signal, rate=SAMPLE_RATE, fade_samples=100, peak=27000 / 32767):
    sig = np.asarray(signal, dtype=np.float64).copy()
    if fade_samples > 0 and len(sig) > fade_samples * 2:
        fade = np.linspace(0.0, 1.0, fade_samples)
        sig[:fade_samples] *= fade
        sig[-fade_samples:] *= fade[::-1]
    peak_val = float(np.max(np.abs(sig)))
    if peak_val > 1e-9:
        sig = sig / peak_val * peak
    data = np.rint(np.clip(sig, -1.0, 1.0) * 32767.0).astype("<i2")
    with wave.open(str(OUT / (name + ".wav")), "wb") as f:
        f.setparams((1, 2, rate, 0, "NONE", ""))
        f.writeframes(data.tobytes())


def load_real(rel_path, start_s, duration_s, rate=REAL_RATE):
    src = SFX_ROOT / rel_path
    if not src.is_file():
        return None
    raw = subprocess.check_output(
        [
            "ffmpeg",
            "-v",
            "error",
            "-ss",
            f"{start_s:.3f}",
            "-t",
            f"{duration_s:.3f}",
            "-i",
            str(src),
            "-ac",
            "1",
            "-ar",
            str(rate),
            "-f",
            "s16le",
            "-",
        ]
    )
    return np.frombuffer(raw, dtype="<i2").astype(np.float64) / 32768.0


def make_seamless_loop(sig, crossfade_s=0.35, rate=REAL_RATE):
    """Equal-power crossfade the tail over the head so a real recording loops seamlessly."""
    cf = min(int(round(crossfade_s * rate)), len(sig) // 4)
    if cf <= 1:
        return sig
    body = sig[:-cf].copy()
    tail = sig[-cf:]
    t = np.linspace(0.0, np.pi * 0.5, cf)
    # Equal-power fade-in on head + fade-out on tail.
    body[:cf] = body[:cf] * np.sin(t) + tail * np.cos(t)
    return body


def install_real_train_sounds():
    """Replace Norddal's train, whistle, steam, bell and clock audio with real SFX."""
    installed = set()

    # 1. Moving steam train loop (Royal Hudson 4-6-4 rhythmic engine + rail clatter + sizzle).
    wheels = load_real(
        "Sonniss.com - GDC 2019 - Game Audio Bundle/Airborne Sound - Steam Train/"
        "Train,Steam,4-6-4,Royal Hudson,H1e Class,No 2860,Ride,Engine,Rail Clatter,Rhythmic,Constant,Sizzle,Loop.wav",
        1.0,
        12.4,
    )
    if wheels is not None:
        write("wheels", make_seamless_loop(wheels, 0.45), rate=REAL_RATE, fade_samples=0, peak=0.90)
        installed.add("wheels")

    # 1b. Light coach bogie wheel clatter / rail crunching loop (no engine chug).
    bogies = load_real(
        "Sonniss.com - GDC 2019 - Game Audio Bundle/The Sound Pack Tree - Trains/"
        "232300 - Fast Freightliner Wagon Clanks.wav",
        30.0,
        10.4,
    )
    if bogies is not None:
        lp = butter(2, 2600.0, fs=REAL_RATE, output="sos")
        soft = make_seamless_loop(sosfilt(lp, bogies), 0.45)
        write("bogies", soft, rate=REAL_RATE, fade_samples=0, peak=0.58)
        installed.add("bogies")

    # 2. Stationary locomotive idle & periodic steam pressure release loop.
    idle = load_real(
        "Sonniss.com - GDC 2019 - Game Audio Bundle/Tone Glow Libraries - Steam Trains/"
        "Steam Train Arrival, Rail Clatter, Brakes Squeal, Idle, Mic on Locomotive.wav",
        30.0,
        10.5,
    )
    blast = load_real(
        "Sonniss.com - GDC 2019 - Game Audio Bundle/The Sound Pack Tree - Trains/"
        "166000 - Steam Blasts.wav",
        0.05,
        1.55,
    )
    if idle is not None:
        bed = make_seamless_loop(idle, 0.5)
        bed = bed / max(float(np.max(np.abs(bed))), 1e-6) * 0.55
        if blast is not None:
            b = blast / max(float(np.max(np.abs(blast))), 1e-6) * 0.48
            env = np.ones_like(b)
            n = min(int(0.08 * REAL_RATE), len(b) // 4)
            env[:n] = np.linspace(0.0, 1.0, n)
            env[-n * 2:] = np.linspace(1.0, 0.0, n * 2)
            b *= env
            pos = int(3.2 * REAL_RATE)
            end = min(pos + len(b), len(bed))
            bed[pos:end] += b[: end - pos]
        write("steam", bed, rate=REAL_RATE, fade_samples=0, peak=0.84)
        installed.add("steam")

    # 3. Departure / station captured steam whistle (Royal Hudson 4-6-4 whistle).
    station_w = load_real(
        "Sonniss.com - GDC 2019 - Game Audio Bundle/Airborne Sound - Steam Train/"
        "Train,Steam,4-6-4,Royal Hudson,H1e Class,No 2860,Whistle,Engine POV,Tired - While moving.wav",
        1.65,
        3.25,
    )
    if station_w is not None:
        write("station", station_w, rate=REAL_RATE, fade_samples=int(0.06 * REAL_RATE), peak=0.88)
        installed.add("station")

    # 4. Victory / tunnel echo low-pitched steam locomotive whistle.
    tunnel_w = load_real(
        "Sonniss.com - GDC 2020 - Game Audio Bundle/On The Fly Audio - Steam Engines Real & Foley/"
        "Steamtrain approach with steam whistle in tunnel low pitch and pass by - MKH8040SMK-OTFA.wav",
        26.3,
        4.2,
    )
    if tunnel_w is not None:
        write("whistle", tunnel_w, rate=REAL_RATE, fade_samples=int(0.08 * REAL_RATE), peak=0.90)
        installed.add("whistle")

    # 5. Bridge demolition countdown warning bell (real railroad crossing signal bell loop).
    bell = load_real(
        "Sonniss.com - GDC 2019 - Game Audio Bundle/The Sound Pack Tree - Trains/"
        "206700 - Railroad Crossing Signal Bell - Loop.wav",
        0.5,
        6.3,
    )
    if bell is not None:
        write("bell", make_seamless_loop(bell, 0.25), rate=REAL_RATE, fade_samples=0, peak=0.86)
        installed.add("bell")

    # 6. Station clock ticking loop (real antique clock tick).
    clk = load_real(
        "Sonniss.com - GDC 2020 - Game Audio Bundle/344 Audio - Tick Tock/"
        "Antique Clicker 2, Clock, Ticking, Tick, Tock, Click, Rhythm, Time, Watch, Countdown.wav",
        1.0,
        8.2,
    )
    if clk is not None:
        write("clock", make_seamless_loop(clk, 0.2), rate=REAL_RATE, fade_samples=0, peak=0.72)
        installed.add("clock")

    return installed


def generate():
    OUT.mkdir(exist_ok=True, parents=True)
    installed = install_real_train_sounds()
    t = clock(3)
    for name, freq in (("delivery", 726), ("order", 812)):
        strikes = t % 3
        partials = sum(
            tone(strikes, freq * k) * np.exp(-strikes * (2 + k)) / k
            for k in (1, 1.52, 2.11, 2.76, 3.7)
        )
        write(name, partials * np.minimum(1, strikes * 420))
    # Preserve the original noise sequence for the remaining atmospheric cues.
    RNG.standard_normal(2 * len(t))
    t = clock(4)
    RNG.standard_normal(3 * len(t))
    key = np.zeros_like(t)
    for tick in (0.1, 0.23, 0.51, 0.71, 0.89, 1.6, 1.94, 2.16, 2.32, 2.65, 3.26):
        dt = np.maximum(t - tick, 0)
        key += (tone(dt, 1050) + 0.6 * tone(dt, 1750)) * np.exp(-dt * 74)
    write("key", key)
    write("ice", air(t, 400) * 0.2 + tone(t, 312) * np.sin(t * np.pi / 4) ** 8 + np.roll(key, 5120) * 0.08)
    crackle = RNG.random(t.shape) ** 560
    write("fire", air(t, 650) * 0.19 + crackle * air(t, 6200))
    t = clock(5)
    write("rumble", (air(t, 136) + 0.24 * air(t, 1100)) * np.minimum(1, t / 3))
    t = clock(7)
    crash = np.maximum(0, t - 1.6)
    write(
        "fall",
        tone(t, 95) * np.exp(-t)
        + (air(t, 280) + 0.4 * air(t, 4400)) * np.minimum(1, crash * 4) * np.exp(-crash * 0.56)
        + tone(crash, 376) * np.exp(-crash * 1.2),
    )

    RNG.standard_normal(2 * 9 * SAMPLE_RATE)
    t = clock(12)
    gust = 0.46 + 0.28 * tone(t, 1 / 12) + 0.19 * tone(t, 1 / 4)
    write(
        "wind",
        air(t, 390) * gust
        + 0.15 * air(t, 1450) * gust**2
        + tone(t + 0.02 * tone(t, 1 / 6), 256) * gust**4 * 0.24,
    )
    if "bogies" not in installed and not (OUT / "bogies.wav").exists():
        tb = clock(6)
        pulse = 0.55 + 0.45 * np.abs(np.sin(tb * np.pi * 2.4)) ** 6
        write("bogies", air(tb, 1600) * 0.35 * pulse, peak=0.45)
    print("Installed real SFX:", sorted(installed))


if __name__ == "__main__":
    generate()
