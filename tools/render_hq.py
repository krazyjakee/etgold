"""Render HQ transmissions from mono 22,050 Hz PCM16 masters named <line id>.wav.

Run with Python 3, NumPy, SciPy, FFmpeg (libvorbis) and the Sonniss source library.
Only the resulting Oggs and index are needed at runtime.
"""
import argparse
import hashlib
import subprocess
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import numpy as np
from scipy.io import wavfile
from scipy.signal import butter, sosfilt

RATE = 22050
DEST = Path(__file__).resolve().parents[1] / 'crates/etgold-client/assets/sounds/hq'
BAND = butter(3, (260, 3600), 'bandpass', fs=RATE, output='sos')


def at(t):
    return round(t * RATE)


def excerpt(source, start, length, band, envelope, rms_db):
    raw = subprocess.check_output([
        'ffmpeg', '-v', 'error', '-i', str(source), '-t', str(start + length + .1),
        '-ac', '1', '-ar', str(RATE), '-f', 'f32le', '-'
    ])
    filt = butter(2, band, 'bandpass', fs=RATE, output='sos')
    noise = sosfilt(filt, np.frombuffer(raw, '<f4'))[at(start):][:at(length)]
    noise *= np.interp(np.arange(len(noise)) / RATE, *zip(*envelope))
    return noise * (10 ** (rms_db / 20) / np.sqrt(np.mean(noise ** 2)))


def effects(sfx):
    library = sfx / 'Sonniss.com - GDC 2016- Game Audio Bundle'
    buttons = library / '3maze -  Buttons and Switches'
    cb = sfx / 'Sonniss.com - GDC - Game Audio Bundle/Soundopolis - CB Radio'
    radios = library / 'Sergey Eybog - Handheld Tranceivers'
    cobra = radios / 'Walkie Talkie,Cobra MicroTalk,Radio Communication,End,Noise Squelch,Beep,Series.wav'
    hiss = radios / 'Walkie Talkie,Cobra MicroTalk,Radio Communication,Static,No Speech,03.wav'
    kenwood = radios / ('Walkie Talkie,Kenwood TK-3107 FM,Radio Communication,No Speech,'
                        'Static,Feedback Squelch,Manipulations.wav')
    clicks = [
        excerpt(buttons / name, start, .076, (190, 3900),
                [(0, 0), (.005, 1), (.044, .95), (.076, 0)], -32)
        for name, start in [('vintage_radio_button_006.wav', .048),
                            ('button_on_off_064.wav', .047),
                            ('switch_on_042.wav', .078)]
    ]

    def burst(source, start, length, band, level, sustain):
        return excerpt(source, start, length, band,
                       [(0, 0), (.004, 1), (length * sustain, .85), (length, 0)], level)

    # Keep all noise inside the existing lead-in and release silence. Avoid the
    # Cobra's electronic beeps and the middle of the Kenwood feedback sweep.
    opens = [
        burst(cb / 'CB Radio_Freq 08_Static_Fienup_001.wav', 2.24, .132, (380, 3500), -22.5, .30),
        burst(cb / 'CB Radio_Freq 06_Static_Fienup_001.wav', 1.65, .088, (500, 3050), -23, .53),
        burst(hiss, 1.1, .115, (650, 4200), -24, .37),
        burst(kenwood, 4.274, .121, (260, 3600), -23.5, .71),
        burst(kenwood, 5.396, .109, (420, 3900), -24, .52),
    ]
    closes = [
        burst(cobra, 1.643, .162, (340, 3450), -22, .80),
        burst(kenwood, 4.024, .186, (300, 3200), -23.5, .67),
        burst(hiss, 4.5, .094, (540, 4000), -23, .72),
        burst(cb / 'CB Radio_Freq 06_Static_Fienup_001.wav', 2.1, .145, (320, 2800), -23, .43),
        burst(kenwood, 4.505, .136, (500, 3600), -24, .66),
    ]
    return clicks, opens, closes


def render(master, fx):
    rate, pcm = wavfile.read(master)
    if rate != RATE or pcm.ndim != 1 or pcm.dtype != np.int16:
        raise ValueError(f'{master} must be mono PCM16 at {RATE} Hz')
    signal = pcm.astype(float) / 32768
    signal = np.pad(signal, (at(.16), at(.22)))
    release = len(signal) - at(.22)
    static = np.random.default_rng(1940).standard_normal(len(signal)) * .012
    mix = sosfilt(BAND, np.tanh(4 * signal) + static)
    mix *= .89 / max(np.max(np.abs(mix)), 1e-9)
    mix *= np.interp(np.arange(len(mix)), [at(.095), at(.128), release, release + at(.03)],
                     [0, 1, 1, 0])
    # Stable per cue, independent of render order or additions to the script.
    a, b, c, d = hashlib.sha256(master.stem.encode()).digest()[:4]
    clicks, opens, closes = fx
    opening, closing = opens[a % len(opens)], closes[b % len(closes)]
    click_out = release + min(at(.14), len(closing) - at(.035))
    for offset, sound in [(at(.006), clicks[c % len(clicks)]),
                          (at(.029), opening), (release, closing),
                          (click_out, .8 * clicks[d % len(clicks)])]:
        mix[offset:offset + len(sound)] += sound
    mix /= max(1, np.max(np.abs(mix)) / .98)
    dest = DEST / master.with_suffix('.ogg').name
    subprocess.run([
        'ffmpeg', '-v', 'error', '-y', '-f', 'f32le', '-ar', str(RATE), '-ac', '1',
        '-i', '-', '-c:a', 'libvorbis', '-q:a', '4', '-fflags', '+bitexact',
        '-flags:a', '+bitexact', str(dest)
    ], input=mix.astype('<f4').tobytes(), check=True)
    return (1000 * len(mix) + RATE - 1) // RATE


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('masters', type=Path)
    parser.add_argument('--sfx', type=Path, default=Path('/mnt/assets/SFX'))
    args = parser.parse_args()
    fx = effects(args.sfx)
    ids = sorted(row.split('\t')[0] for row in (DEST / 'lines.tsv').read_text().splitlines())
    with ThreadPoolExecutor(4) as pool:
        durations = pool.map(lambda key: render(args.masters / f'{key}.wav', fx), ids)
        entries = ''.join(f'    clip!("{key}", {ms}),\n' for key, ms in zip(ids, durations))
    (DEST / 'index.in').write_text('// Generated by tools/render_hq.py\n&[\n' + entries + ']\n')


if __name__ == '__main__':
    main()
