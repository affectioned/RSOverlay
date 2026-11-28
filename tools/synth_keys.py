"""Generated keyboard sounds: a soft, foam-damped 'thock' (modal synthesis).

Each key press = a few damped low resonances (the keycap + case body), a
tiny band-limited noise tick (the switch bottoming out), a smooth attack,
and a gentle lowpass. No recordings involved, so no licence strings.

Usage: python tools/synth_keys.py crates/rsoverlay-audio/assets/soft
"""
import os
import sys
import wave
import numpy as np

SR = 44100
rng_master = np.random.default_rng(20261128)


def onepole_lp(x, fc):
    a = np.exp(-2 * np.pi * fc / SR)
    y = np.empty_like(x)
    acc = 0.0
    for i, v in enumerate(x):
        acc = (1 - a) * v + a * acc
        y[i] = acc
    return y


def bandnoise(n, lo, hi, rng):
    x = rng.standard_normal(n)
    x = onepole_lp(x, hi)
    x = x - onepole_lp(x, lo)
    return x / (np.abs(x).max() + 1e-9)


def hit(f0, body_ms, tick=0.16, length_ms=100, rng=None, drop=0.06):
    n = int(SR * length_ms / 1000)
    t = np.arange(n) / SR
    # Pitch sags a little as the cap settles: sounds 'rounder'.
    f = f0 * (1 + drop * np.exp(-t / 0.006))
    phase = 2 * np.pi * np.cumsum(f) / SR
    tau = body_ms / 1000
    body = (
        1.00 * np.sin(phase) * np.exp(-t / tau)
        + 0.35 * np.sin(2.31 * phase + 0.7) * np.exp(-t / (tau * 0.45))
        + 0.12 * np.sin(3.97 * phase + 1.9) * np.exp(-t / (tau * 0.25))
    )
    tk = bandnoise(n, 700, 2600, rng) * np.exp(-t / 0.0025) * tick
    x = body + tk
    # 1.5 ms raised-cosine attack: no click at the start.
    a = int(SR * 0.0015)
    x[:a] *= 0.5 - 0.5 * np.cos(np.linspace(0, np.pi, a))
    x = onepole_lp(onepole_lp(x, 5200), 5200)
    # 10 ms fade at the end.
    f = int(SR * 0.010)
    x[-f:] *= np.linspace(1, 0, f)
    return x


def master(x, rms_db=-21.0, peak_db=-10.0):
    active = x[np.abs(x) > np.abs(x).max() * 0.05]
    rms = np.sqrt(np.mean(active ** 2)) + 1e-12
    x = x * (10 ** (rms_db / 20) / rms)
    pk = np.abs(x).max()
    lim = 10 ** (peak_db / 20)
    if pk > lim:
        x = x * (lim / pk)
    return x


def write(path, x):
    pcm = np.clip(np.round(x * 32767), -32768, 32767).astype('<i2')
    with wave.open(path, 'wb') as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(SR)
        w.writeframes(pcm.tobytes())


def space(f0, rng):
    x = hit(f0, 30, tick=0.08, length_ms=118, rng=rng)
    # Stabiliser: a second, softer touch a few ms later.
    d = int(SR * 0.007)
    y = hit(f0 * 1.9, 14, tick=0.05, length_ms=118, rng=rng) * 0.35
    x[d:] += y[: len(x) - d]
    return x


def sounds():
    r = lambda: np.random.default_rng(rng_master.integers(1 << 30))
    return {
        'key': master(hit(430, 20, rng=r())),
        'key2': master(hit(452, 19, rng=r())),
        'key3': master(hit(410, 21, rng=r())),
        'space': master(space(300, r()), rms_db=-20.5),
        'space2': master(space(284, r()), rms_db=-20.5),
        'enter': master(hit(345, 27, tick=0.12, length_ms=115, rng=r()), rms_db=-20.5),
        'backspace': master(hit(385, 22, rng=r())),
        'modifier': master(hit(520, 14, tick=0.09, length_ms=85, rng=r()), rms_db=-23.0),
    }


if __name__ == '__main__':
    s = sounds()
    for out in sys.argv[1:]:
        for name, x in s.items():
            write(os.path.join(out, name + '.wav'), x)
    for name, x in s.items():
        d = np.sum(np.diff(x) ** 2) / np.sum(x ** 2)
        print(f'{name:10s} {len(x) / SR * 1000:5.0f} ms  peak {20 * np.log10(np.abs(x).max()):6.1f} dB  bright {d:.4f}  start {abs(x[0]):.4f}')
