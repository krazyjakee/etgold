"""Generate Norddal radio calls with Piper's en_GB-northern_english_male-medium.

Pass the path to the .onnx model with its .onnx.json alongside. See README for credits.
"""
from pathlib import Path
import sys

import numpy as np
from piper_tts import PiperVoice, SynthesisConfig
from scipy.signal import butter, sosfilt

from sounds import SAMPLE_RATE, write

LINES = {
    "hall": "Take the ticket hall. Hold it for fifteen seconds.",
    "escort": "Board the train. Escort it to the Narvik tunnel.",
    "hut": "Cross the ice. Hold the telegraph hut for ninety seconds.",
    "orders": "Collect the orders at the telegraph hut.",
    "recover": "Orders down! Recover the dispatch.",
    "carry": "Get the orders to the office below the bridge.",
    "cover": "Cover the courier. Secure the lower bridge office.",
    "start": "Use the bridge office to start the countdown.",
    "guard": "Countdown started. Hold the bridge office!",
    "cancel": "Save the bridge! Cancel the countdown in the lower office.",
    "slide": "Avalanche! Clear the north road!",
}


def generate(model):
    voice = PiperVoice.load(model)
    rng = np.random.default_rng(1940)
    config = SynthesisConfig(length_scale=0.93)
    band = butter(3, (260, 3600), "bandpass", fs=SAMPLE_RATE, output="sos")
    for name, line in LINES.items():
        signal = np.concatenate([chunk.audio_float_array for chunk in
                                 voice.synthesize(line, syn_config=config)])
        signal = np.pad(signal, (1400, 1600))
        # Mild transmitter saturation with a short squelch at each end.
        t = np.arange(len(signal)) / SAMPLE_RATE
        edge = np.minimum(t, t[-1] - t)
        static = rng.standard_normal(len(t)) * (0.012 + 0.19 * np.exp(-edge * 44))
        radio = sosfilt(band, np.tanh(4 * signal) + static)
        write("hq_" + name, radio, peak=0.89)


if __name__ == "__main__":
    generate(Path(sys.argv[1]))
