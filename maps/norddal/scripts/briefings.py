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
    "hall": "Take the ticket hall. Get more men inside to capture it faster.",
    "escort": "Board the train. Escort it to the Narvik tunnel.",
    "hut": "Split up! Use the northern telegraph and connect the receiver below the bridge.",
    "orders": "Dispatch back at the hut. Connect the lower office receiver.",
    "recover": "Orders down! Recover them or connect the lower office.",
    "carry": "Signal sent! Beat the wire. Run the orders to the lower bridge office.",
    "cover": "Signal sent! Connect the receiver below the bridge.",
    "start": "Orders received! Use the lower office receiver to start the countdown.",
    "guard": "Countdown started. Hold the bridge office!",
    "cancel": "Save the bridge! Cancel the countdown in the lower office.",
    "slide": "Avalanche! Clear the north road!",
    "cut": "The Allies have linked the office! Disconnect the receiver below the bridge.",
    "transmit": "Receiver connected. Use the telegraph in the northern hut.",
    "linked": "The signal is on its way. Defend the lower office or run the dispatch.",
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
