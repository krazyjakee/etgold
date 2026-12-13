"""Build Norddal's mono PCM WAV loops and one-shot cues.

Railway and environmental sounds are sourced from real recordings in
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


def build_telegraph_key(rate=REAL_RATE):
    """Build an authentic 1940s railway Morse telegraph loop ('CQ NORDDAL BRU').

    Combines real Sonniss electromagnetic relay down-stroke clacks, lighter mechanical
    brass up-stroke release clicks, 50 Hz European transformer coil hum, subtle line
    static, and a warm CW telegraph monitor tone with timber-hut early reflections.
    Falls back gracefully to synthesized brass sounder transients when SFX_ROOT is absent.
    """
    morse_table = {
        "A": ".-",
        "B": "-...",
        "C": "-.-.",
        "D": "-..",
        "L": ".-..",
        "N": "-.",
        "O": "---",
        "Q": "--.-",
        "R": ".-.",
        "U": "..-",
    }
    message = "CQ NORDDAL BRU"
    dit = 0.072  # ~16.7 WPM wartime railway operator pace
    trng = np.random.default_rng(19400415)

    # Collect (start_s, duration_s) for every dit and dah.
    events = []
    cursor = 0.45
    for wi, word in enumerate(message.split(" ")):
        if wi > 0:
            cursor += dit * 7.0
        for li, ch in enumerate(word):
            if li > 0:
                cursor += dit * 3.0
            code = morse_table[ch]
            for si, sym in enumerate(code):
                if si > 0:
                    cursor += dit * 1.0
                # Slight human operator micro-timing variation (+-4%).
                dur = dit * (3.0 if sym == "-" else 1.0) * (1.0 + trng.uniform(-0.04, 0.04))
                events.append((cursor, dur))
                cursor += dur
    total_s = cursor + 1.35
    n_samples = int(round(total_s * rate))
    t = np.arange(n_samples) / rate

    # Load real mechanical relay / brass click transients & coil hum if available.
    relay_path = (
        "Sonniss.com - GDC 2018 - Game Audio Bundle/"
        "Omar Alvarado - Household, kitchen and hotel sounds/"
        "Electric power surge protector turned on with beep and loud relay clicks, pause, relay click with buzz2.wav"
    )
    halda_path = (
        "Sonniss.com - GDC 2019 - Game Audio Bundle/Pole Position - Typewriters/"
        "Typewriter_t5_Halda_classroom_small_close_dist.wav"
    )
    hum_path = (
        "Sonniss.com - GDC 2024 - Game Audio Bundle/InMotionAudio - Morse Code/"
        "ELECEmf_Hum03_InMotionAudio_MorseCodeSamples.wav"
    )
    static_path = (
        "Sonniss.com - GDC 2018 - Game Audio Bundle/CFry – Shortwave/Radio Static 9.wav"
    )

    def clicks(path, offsets, duration, fade_s):
        clips = []
        for offset in offsets:
            seg = load_real(path, offset, duration, rate=rate)
            if seg is None or len(seg) < 3:
                continue
            peak = np.max(np.abs(seg))
            if peak <= 1e-5:
                continue
            seg /= peak
            fade = min(len(seg) // 3, int(fade_s * rate))
            seg[-fade:] *= np.linspace(1.0, 0.0, fade)
            clips.append(seg)
        return clips

    down_clicks = clicks(relay_path, (9.708, 1.282), 0.055, 0.015)
    up_clicks = clicks(halda_path, (4.572, 5.856), 0.045, 0.012)
    used_real = bool(down_clicks and up_clicks)

    def synth_click(dur_s, freq_a, freq_b, decay):
        ct = np.arange(int(dur_s * rate)) / rate
        burst = trng.standard_normal(len(ct)) * np.exp(-ct * 260.0)
        body = (np.sin(2 * np.pi * freq_a * ct) + 0.55 * np.sin(2 * np.pi * freq_b * ct)) * np.exp(-ct * decay)
        sig = 0.65 * burst + 0.55 * body
        return sig / max(float(np.max(np.abs(sig))), 1e-6)

    if not down_clicks:
        down_clicks = [synth_click(0.045, 1950.0, 3420.0, 95.0)]
    if not up_clicks:
        up_clicks = [synth_click(0.035, 2650.0, 4600.0, 130.0)]

    # Mahogany plinth resonance impulse (adds warm wooden desk body to the brass sounder).
    wt = np.arange(int(0.055 * rate)) / rate
    wood_thump = (
        0.70 * np.sin(2 * np.pi * 315.0 * wt) * np.exp(-wt * 72.0)
        + 0.38 * np.sin(2 * np.pi * 680.0 * wt) * np.exp(-wt * 115.0)
    )

    mech = np.zeros(n_samples, dtype=np.float64)
    cw_env = np.zeros(n_samples, dtype=np.float64)
    ramp_n = int(0.0045 * rate)
    ramp_up = 0.5 - 0.5 * np.cos(np.linspace(0.0, np.pi, ramp_n))
    ramp_dn = ramp_up[::-1]

    def stamp(buf, start_idx, clip, gain, stretch=1.0):
        if abs(stretch - 1.0) > 1e-3:
            xp = np.arange(len(clip))
            xq = np.linspace(0, len(clip) - 1, max(8, int(round(len(clip) / stretch))))
            clip = np.interp(xq, xp, clip)
        end = min(start_idx + len(clip), len(buf))
        if start_idx >= 0 and end > start_idx:
            buf[start_idx:end] += clip[: end - start_idx] * gain

    for idx, (start_s, dur_s) in enumerate(events):
        i0 = int(round(start_s * rate))
        i1 = min(int(round((start_s + dur_s) * rate)), n_samples - 1)
        # Mechanical brass sounder down-stroke (heavier anvil clack + mahogany plinth thump).
        d_clip = down_clicks[idx % len(down_clicks)]
        d_gain = trng.uniform(0.78, 0.96)
        stamp(mech, i0, d_clip, d_gain, stretch=trng.uniform(0.95, 1.06))
        stamp(mech, i0, wood_thump, d_gain * 0.28)
        # Lighter spring-return up-stroke release click on the upper brass screw.
        u_clip = up_clicks[idx % len(up_clicks)]
        u_gain = trng.uniform(0.36, 0.48)
        stamp(mech, i1, u_clip, u_gain, stretch=trng.uniform(1.04, 1.15))
        stamp(mech, i1, wood_thump, u_gain * 0.14)
        # Smooth CW telegraph tone envelope for this dit/dah.
        seg_len = max(i1 - i0, 2 * ramp_n)
        if i0 + seg_len <= n_samples:
            env = np.ones(seg_len, dtype=np.float64)
            env[:ramp_n] = ramp_up
            env[-ramp_n:] = ramp_dn
            cw_env[i0 : i0 + seg_len] = np.maximum(cw_env[i0 : i0 + seg_len], env)

    # Warm vintage 685 Hz CW receiver monitor sidetone with gentle coil harmonics & subtle drift.
    wobble = 0.0018 * np.sin(2 * np.pi * 1.3 * t)
    phase = 2 * np.pi * 685.0 * (t + wobble)
    cw_wave = (
        0.84 * np.sin(phase)
        + 0.14 * np.sin(2.0 * phase + 0.4)
        + 0.04 * np.sin(3.0 * phase + 0.9)
    )
    cw_sig = cw_wave * cw_env

    # Band-shape the combined sounder + CW slightly for warm vintage realism.
    lp_mech = butter(2, 7200.0, fs=rate, output="sos")
    hp_mech = butter(2, 110.0, btype="highpass", fs=rate, output="sos")
    mech = sosfilt(lp_mech, sosfilt(hp_mech, mech))

    dry = mech * 0.72 + cw_sig * 0.34

    # Small wooden telegraph hut early reflections for spatial realism.
    wet = dry.copy()
    for delay_ms, gain in ((11.0, 0.16), (23.0, 0.11), (39.0, 0.06)):
        d_n = int(round(delay_ms * 0.001 * rate))
        wet[d_n:] += dry[:-d_n] * gain

    # Subtle continuous European 50 Hz transformer coil hum + faint overhead wire static.
    hum = load_real(hum_path, 1.0, total_s + 0.6, rate=rate)
    if hum is not None and len(hum) >= n_samples:
        hum = hum[:n_samples]
        hum = hum / max(float(np.max(np.abs(hum))), 1e-6)
        lp_hum = butter(2, 420.0, fs=rate, output="sos")
        wet += sosfilt(lp_hum, hum) * 0.055
    else:
        wet += (0.025 * np.sin(2 * np.pi * 50.0 * t) + 0.015 * np.sin(2 * np.pi * 150.0 * t))

    static = load_real(static_path, 4.0, total_s + 0.6, rate=rate)
    if static is not None and len(static) >= n_samples:
        static = static[:n_samples]
        static = static / max(float(np.max(np.abs(static))), 1e-6)
        bp = butter(2, [450.0, 2800.0], btype="bandpass", fs=rate, output="sos")
        wet += sosfilt(bp, static) * 0.028

    return make_seamless_loop(wet, 0.30, rate=rate), used_real


def install_real_train_sounds():
    """Replace Norddal's train, whistle, steam, bell, clock and telegraph audio with real SFX."""
    installed = set()

    # 0. Telegraph hut brass Morse sounder + CW monitor loop ('CQ NORDDAL BRU').
    telegraph_sig, telegraph_real = build_telegraph_key(rate=REAL_RATE)
    if telegraph_real or not (OUT / "key.wav").exists():
        write("key", telegraph_sig, rate=REAL_RATE, fade_samples=0, peak=0.84)
    if telegraph_real:
        installed.add("key")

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


def install_ambience():
    """Filter distant sounds, crossfade the continuous beds and soften the transients."""
    cues = (
        # Name, Sonniss bundle, recording, start, duration, band (Hz), loop crossfade.
        ("polar", 2023, "344 Audio - Haunting Ambiences Vol. 2/"
         "Strong Wind Gusts, Arctic, Polar, Icy, Endless.wav", 48, 38, (74, 3400), 2),
        ("canopy", 2024, "Pole Position - Wind In Trees/"
         "Wind - Cherry Tree - Strong - Bed - On Ground - ORTF - CMC6.wav",
         29, 27, (160, 6100), 1.5),
        ("melt", 2023, "BluezoneCorp - Biohazard - Organic Textures and Ambiences/"
         "Bluezone_BC0280_biohazard_atmos_background_cave_trickle_002.wav",
         3, 24, (94, 5400), 1),
        ("ice", 2023, "BluezoneCorp - Ice Cracking/Bluezone_BC0278_ice_crack_break_002.wav",
         0, 4, (90, 4200), 0),
        ("girder", 2017, "SoundBits - Unsettling Creaks and Squeaks/Metal_Creak_13.wav",
         0, 5.3, (70, 2600), 0),
    )
    installed = set()
    for name, year, path, start, duration, band, crossfade in cues:
        source = f"Sonniss.com - GDC {year} - Game Audio Bundle/{path}"
        audio = load_real(source, start, duration, rate=SAMPLE_RATE)
        if audio is None:
            continue
        filt = butter(2, band, "bandpass", fs=SAMPLE_RATE, output="sos")
        audio = sosfilt(filt, audio)
        if crossfade:
            audio = make_seamless_loop(audio, crossfade, rate=SAMPLE_RATE)
        write(name, audio, fade_samples=0 if crossfade else 300, peak=0.75)
        installed.add(name)
    return installed


def build_avalanche():
    """A slab breaking loose, a five-second descent and a long powder tail."""
    glacier = "Sonniss.com - GDC 2017 - Game Audio Bundle/Mattia Cellotto - Glacier Ice/"
    crack = load_real(glacier + "Ice,Block,Crack,Distant,Medium_03.wav", 0, 5, SAMPLE_RATE)
    impact = load_real(glacier + "Iceberg,Designed,Impact,Crack,Shatter,Huge_08.wav",
                       0, 8, SAMPLE_RATE)
    rubble = load_real("Sonniss.com - GDC 2018 - Game Audio Bundle/"
                       "Soundrangers - Foley Elements Rocks, Dirt And Stone/rockslide_02.wav",
                       0, 6, SAMPLE_RATE)
    if any(s is None or not len(s) for s in (crack, impact, rubble)):
        return

    t = clock(13)
    rng = np.random.default_rng(19400416)
    roar = np.zeros_like(t)
    for cutoff, gain in ((105, 0.26), (420, 0.13), (2800, 0.055)):
        filt = butter(2, (32, cutoff), "bandpass", fs=SAMPLE_RATE, output="sos")
        bed = sosfilt(filt, rng.standard_normal(len(t)))
        roar += gain * bed / bed.std()
    roar *= np.interp(t, [0, 1, 3.7, 5, 6.5, 9, 13], [0, .18, .65, 1, .8, .27, 0])

    def layer(recording, start, speed, level):
        offset = round(start * SAMPLE_RATE)
        sample = np.arange(0, len(recording), speed)[:len(t) - offset]
        grain = np.interp(sample, np.arange(len(recording)), recording)
        grain[-min(len(grain), 2205):] *= np.linspace(1, 0, min(len(grain), 2205))
        roar[offset:offset + len(grain)] += grain * level / max(.001, np.max(np.abs(grain)))

    layer(crack, 0, .88, .8)
    layer(impact, .44, .68, .7)
    for i in range(8):
        layer(rubble, 1.1 + i * .65, rng.uniform(.48, .9), .16 + .16 * np.sin(i * .45))
    layer(impact, 4.9, .85, .95)
    # A diffuse, quiet valley echo stays audible everywhere. The spatial layer
    # carries the attack and falling debris only as far as the surrounding hills.
    mix = np.tanh(roar * 1.4)
    low = butter(3, 180, "lowpass", fs=SAMPLE_RATE, output="sos")
    echo = sosfilt(low, mix)
    for delay, gain in ((.29, .46), (.74, .26)):
        gap = round(delay * SAMPLE_RATE)
        echo[gap:] += gain * echo[:-gap].copy()
    write("rumble", echo, fade_samples=600, peak=.24)
    write("slide_close", mix, fade_samples=300, peak=.90)


def generate():
    OUT.mkdir(exist_ok=True, parents=True)
    installed = install_real_train_sounds() | install_ambience()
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
    RNG.standard_normal(4 * len(t))
    crackle = RNG.random(t.shape) ** 560
    write("fire", air(t, 650) * 0.19 + crackle * air(t, 6200))
    t = clock(5)
    RNG.standard_normal(2 * len(t))
    build_avalanche()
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
