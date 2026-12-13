"""Synthesize Norddal's mono PCM loops and one-shot cues without sampled recordings."""

from pathlib import Path
import wave

import numpy as np
from scipy.signal import butter, sosfilt

SAMPLE_RATE = 22050
OUT = Path(__file__).resolve().parents[1] / "src/sound/norddal"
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


def write(name, signal):
    fade = np.linspace(0, 1, 100)
    signal[:100] *= fade
    signal[-100:] *= fade[::-1]
    data = np.rint(signal / np.max(np.abs(signal)) * 27000).astype("<i2")
    with wave.open(str(OUT / (name + ".wav")), "wb") as f:
        f.setparams((1, 2, SAMPLE_RATE, 0, "NONE", ""))
        f.writeframes(data.tobytes())


def generate():
    OUT.mkdir(exist_ok=True, parents=True)
    t = clock(3)
    for name, freq in (("bell", 538), ("delivery", 726), ("order", 812)):
        strikes = t % (1.5 if name == "bell" else 3)
        partials = sum(tone(strikes, freq*k) * np.exp(-strikes*(2+k)) / k
                       for k in (1, 1.52, 2.11, 2.76, 3.7))
        write(name, partials * np.minimum(1, strikes * 420))
    for name, freq in (("station", 342), ("whistle", 207)):
        w = t + 0.00072 * tone(t, 3) + 0.008 * np.sin(t*2)
        breath = sum(tone(w, freq*k) for k in (1, 1.25, 1.51)) + air(t, 2900) * 0.14
        write(name, breath * np.minimum(1, t*4) * np.clip((2.5-t)*2, 0, 1))
    t = clock(4)
    beat = t % 0.5
    write("wheels", 0.27*air(t, 160) + air(t, 1600)*np.exp(-beat*11)
          + (tone(t, 270) + air(t, 700)) * np.exp(-((beat+0.37) % 0.5)*32))
    key = np.zeros_like(t)
    for tick in (0.1, 0.23, 0.51, 0.71, 0.89, 1.6, 1.94, 2.16, 2.32, 2.65, 3.26):
        dt = np.maximum(t-tick, 0)
        key += (tone(dt, 1050) + 0.6*tone(dt, 1750)) * np.exp(-dt*74)
    write("key", key)
    write("ice", air(t, 400)*0.2 + tone(t, 312)*np.sin(t*np.pi/4)**8 + np.roll(key, 5120)*0.08)
    crackle = RNG.random(t.shape) ** 560
    write("fire", air(t, 650)*0.19 + crackle*air(t, 6200))
    t = clock(5)
    write("rumble", (air(t, 136)+0.24*air(t, 1100)) * np.minimum(1, t/3))
    t = clock(7)
    crash = np.maximum(0, t-1.6)
    write("fall", tone(t, 95)*np.exp(-t) + (air(t, 280)+0.4*air(t, 4400))
          * np.minimum(1, crash*4)*np.exp(-crash*0.56) + tone(crash, 376)*np.exp(-crash*1.2))

    # Local loops have different periods so the stove ticks, wind and steam
    # drift past each other on repeated visits to the platform.
    t = clock(9)
    valve = 0.12 + 0.66*np.exp(-((t-2.1)/0.46)**2) + 0.43*np.exp(-((t-6.5)/1.14)**2)
    write("steam", air(t,4400)*valve + air(t,180)*0.26 + tone(t,86)*0.07)
    t = clock(12)
    gust = 0.46 + 0.28*tone(t,1/12) + 0.19*tone(t,1/4)
    write("wind",air(t,390)*gust + 0.15*air(t,1450)*gust**2
          + tone(t+0.02*tone(t,1/6),256)*gust**4*0.24)
    t = clock(6)
    beat = t % 1
    write("clock", (tone(beat,1470) + tone(beat,922)*tone(t+0.5,0.5)
                    + air(t,3800)*0.55)*np.exp(-beat*61))


if __name__ == "__main__":
    generate()
