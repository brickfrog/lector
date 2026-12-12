#!/usr/bin/env python3
"""Make a blind, constant-gain, loudness-matched pair from two readings of the same passage."""
import argparse
from pathlib import Path
import random
import re
import subprocess
import tempfile


def input_args(path):
    # A render's raw, pre-encoding audio is useful for an engine comparison.
    fmt = ['-f', 's16le', '-ar', '24000', '-ac', '1'] if path.suffix == '.s16' else []
    return ['ffmpeg', '-nostdin', '-hide_banner', '-nostats', *fmt, '-i', path.resolve(),
            '-map', '0:a:0', '-vn', '-map_metadata', '-1', '-map_chapters', '-1']


def measure(path):
    result = subprocess.run([*input_args(path), '-af', 'aresample=24000:ochl=mono,ebur128=peak=true',
                             '-f', 'null', '-'], stderr=subprocess.PIPE, text=True, check=True)
    summary = result.stderr.rsplit('Summary:', 1)[-1]
    loudness = re.search(r'\bI:\s*(-?[\d.]+) LUFS', summary)
    peak = re.search(r'Peak:\s*(-?[\d.]+) dBFS', summary)
    if not loudness or not peak or float(loudness[1]) <= -70:
        raise ValueError(f'No measurable speech in {path}')
    return float(loudness[1]), float(peak[1])


def make_pair(paths, output):
    if output.exists():
        raise FileExistsError(f'Choose a new listening directory: {output}')
    readings = [(path, *measure(path)) for path in paths]
    # Apply one gain per recording. Lower the shared target if either would clip.
    target = min(-24, *(level - peak - 1.5 for _, level, peak in readings))
    random.SystemRandom().shuffle(readings)
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as temp:
        stage = Path(temp) / 'pair'
        stage.mkdir()
        key = []
        for name, (source, level, _) in zip('AB', readings, strict=True):
            path = stage / f'{name}.wav'
            subprocess.run([*input_args(source), '-loglevel', 'error', '-af',
                            f'aresample=24000:ochl=mono,volume={target - level:.2f}dB',
                            '-c:a', 'pcm_s16le', path], check=True)
            actual, peak = measure(path)
            if abs(actual - target) > .2 or peak > -1:
                raise ValueError('Check output levels and peak headroom before listening')
            key.append(f'{name}   {source.name}   {actual:.1f} LUFS   {peak:.1f} dBTP')
        (stage / 'reveal.txt').write_text('\n'.join(key) + '\n')
        (stage / 'scores.csv').write_text(
            'sample,skipped words,repeated words,invented words,pronunciation errors,'
            'speaker changes,fatigue after listening,preference,notes\n'
            'A,,,,,,,,\nB,,,,,,,,\n')
        stage.rename(output)
    print(f'Both readings verified near {target:.1f} LUFS. Score A and B before opening reveal.txt.')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('audio', type=Path, nargs=2, help='FFmpeg audio or Lector audio.s16')
    parser.add_argument('-o', '--out', type=Path, required=True)
    args = parser.parse_args()
    make_pair(args.audio, args.out)
