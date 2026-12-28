"""Offline audio fixture and detector. No device discovery or playback."""

import argparse
from pathlib import Path

import numpy as np
import soundfile as sf

MARKER_COUNT = 50
ANCHOR_MARKERS = 10
MIN_CORRELATION = 0.65
BLOCK_FRAMES = 256
# One least-significant bit of the signed 24-bit FLAC signal.
PCM24_TOLERANCE = 2**-23


def fixture(rate):
    # Reproducible, uncorrelated 5 ms markers at -30 dBFS peak.
    marker_frames = rate // 200
    rng = np.random.default_rng(411)
    markers = rng.uniform(-1.0, 1.0, (MARKER_COUNT, marker_frames))
    markers *= np.hanning(marker_frames)[None, :] * 0.0316
    return markers


def detect(track, rate):
    reference = fixture(rate)
    marker_frames = reference.shape[1]
    audio = np.asarray(track, dtype=float)
    anchor = reference[-ANCHOR_MARKERS:].reshape(-1)
    if len(audio) < len(anchor):
        raise ValueError("Recording too short")
    # Search for the last 50 ms first. Unknown leading capture silence is allowed.
    best = (0.0, 0)
    anchor_norm = np.linalg.norm(anchor)
    step = rate
    for start in range(0, len(audio) - len(anchor) + 1, step):
        chunk = audio[start : start + step + len(anchor) - 1]
        # Linear convolution needs len(chunk) + len(anchor) - 1 samples.
        # Round that capacity up to a power of two and keep fully overlapping windows.
        fft_length = 1 << (len(chunk) + len(anchor) - 2).bit_length()
        cross = np.fft.irfft(
            np.fft.rfft(chunk, fft_length) * np.fft.rfft(anchor[::-1], fft_length), fft_length
        )[len(anchor) - 1 : len(chunk)]
        power = np.r_[0.0, np.cumsum(chunk * chunk)]
        scores = np.abs(cross) / (
            anchor_norm * np.sqrt(np.maximum(1e-16, power[len(anchor) :] - power[: -len(anchor)]))
        )
        peak_index = int(np.argmax(scores))
        best = max(best, (scores[peak_index], start + peak_index))
    if best[0] < MIN_CORRELATION:
        raise ValueError("End marker not detected. Check rate, routing and recording level.")
    offset = best[1] - (MARKER_COUNT - ANCHOR_MARKERS) * marker_frames
    if offset < 0:
        raise ValueError("Capture started too late. Begin recording before playback.")
    observed = audio[offset : offset + marker_frames * MARKER_COUNT].reshape(
        MARKER_COUNT, marker_frames
    )
    gain = (reference * observed).sum(axis=1) / (reference * reference).sum(axis=1)
    correlation = np.abs((reference * observed).sum(axis=1)) / np.maximum(
        np.linalg.norm(reference, axis=1) * np.linalg.norm(observed, axis=1), 1e-16
    )
    # Ignore weak leakage below a tenth of the median gain of the end markers.
    present = (correlation > MIN_CORRELATION) & (
        np.abs(gain) > 0.1 * np.median(np.abs(gain[-ANCHOR_MARKERS:]))
    )
    if not present.any():
        raise ValueError("No matching audio")
    return int(np.argmax(present)), "".join("+" if ok else "-" for ok in present)


def check():
    for rate in [44100, 48000, 96000]:
        reference = fixture(rate)
        for missing in [0, 1, 10, 25, 26]:
            data = reference.copy()
            data[:missing] = 0
            result, marks = detect(
                np.r_[np.zeros(rate + 77), data.ravel() * -0.25, np.zeros(100)], rate
            )
            assert result == missing and marks == "-" * missing + "+" * (MARKER_COUNT - missing)
    try:
        detect(np.zeros(48000), 48000)
    except ValueError:
        pass
    else:
        raise AssertionError
    print("PASS: 15 onset cases, three rates, silent recording rejected")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--integration", action="store_true")
    parser.add_argument("--make", type=Path)
    parser.add_argument("--rate", type=int, choices=[44100, 48000, 96000], default=48000)
    parser.add_argument("--check", type=Path)
    parser.add_argument("--channel", type=int, default=1)
    args = parser.parse_args()
    if args.integration:
        import os
        import subprocess
        import tempfile

        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            (fixture(48000).flatten() * 32767).astype("<i2").tofile(root / "input.pcm")
            env = dict(os.environ, ASIO_ONSET_DIR=temp_dir)
            subprocess.run(
                [
                    "cargo",
                    "test",
                    "--offline",
                    "--locked",
                    "--release",
                    "-p",
                    "asio-desktop",
                    "-j",
                    "1",
                    "desktop_roundtrip",
                ],
                env=env,
                check=True,
            )
            data, rate = sf.read(root / "stall.flac", always_2d=True)
            assert rate == 48000 and data.shape == (3 * BLOCK_FRAMES, 8)
            expected = np.zeros_like(data)
            for channel in range(3):
                expected[channel * BLOCK_FRAMES, channel] = 1.0
            np.testing.assert_allclose(data, expected, rtol=0, atol=PCM24_TOLERANCE)
            print("PASS: stalled ASIO, all three FLAC blocks decoded in order")
            slow, rate = sf.read(root / "slow.flac", always_2d=True)
            assert rate == 48000
            np.testing.assert_allclose(slow, expected, rtol=0, atol=PCM24_TOLERANCE)
            print("PASS: delayed FLAC write and sync, exactly three blocks in order")
            # 24 muted ASIO blocks span 128 ms, straddling markers 25 and 26.
            for muted in [0, 24]:
                data, rate = sf.read(root / f"capture-{muted}.flac", always_2d=True)
                count, marks = detect(data[:, 0], rate)
                print("Model", muted * BLOCK_FRAMES, "muted frames:", marks, count * 5, "ms")
                assert count == 0 if muted == 0 else count in (25, 26)
    elif args.make:
        with args.make.open("xb") as audio_file:
            sf.write(
                audio_file,
                fixture(args.rate).reshape(-1),
                args.rate,
                format="WAV",
                subtype="PCM_16",
            )
    elif args.check:
        with sf.SoundFile(args.check) as audio_file:
            if (
                audio_file.samplerate not in [44100, 48000, 96000]
                or not 1 <= args.channel <= audio_file.channels
            ):
                parser.error("Select an existing channel and use a supported sampling rate")
            data = audio_file.read(frames=audio_file.samplerate * 30, always_2d=True)[
                :, args.channel - 1
            ]
            blocks, marks = detect(data, audio_file.samplerate)
            print(marks)
            print(
                f"Missing prefix estimate: {1000 * (audio_file.samplerate // 200) * blocks / audio_file.samplerate:.2f} ms (one marker ~5 ms)"
            )
    else:
        check()
