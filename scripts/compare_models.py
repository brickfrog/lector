#!/usr/bin/env python3
"""Check both Kokoro contracts against the same complete, original two-chapter book."""
import argparse
import json
from pathlib import Path
import subprocess
import tempfile

from smoke import book

SIGNAL = """<h1>The signal</h1>
<p>“Are you coming?” Mara asked. “Wait, Sam. Look at the clock.”</p>
<p>At 6:45 a.m., Dr. Reed put the blue notebook on the table. He had counted thirteen boats
in the harbor, but only twelve flags. The wind had shifted overnight.
By noon it would be too late to leave.</p>
<p>“What did you read?”</p>
<p>“The note said to lead the way. I read it twice.”</p>
<h1>The return</h1>
<p>The first train left at dawn. Outside the window, a long line of trees ran down the hill
toward the water. Sam watched the shadows move across the fields.
The conductor folded a map and turned to face him.</p>
<p>“That's odd,” she said. “We haven't stopped here since 1998.”</p>"""


def probe(out):
    info = json.loads(subprocess.check_output([
        'ffprobe', '-v', 'error', '-show_chapters', '-show_format', '-of', 'json', out / 'signal.m4b',
    ]))
    starts = [float(c['start_time']) for c in info['chapters']]
    words = json.loads((out / 'signal.json').read_text())
    assert len(starts) == 2 and len(words) == 117
    assert words[65]['end_s'] <= starts[1] + .001 <= words[66]['start_s'] + .002
    assert words[-1]['end_s'] <= float(info['format']['duration']) + .1
    return starts, words


def compare(binary, assets, source, out, voice, frontend, threads):
    def run(*args):
        subprocess.run([binary, '--assets', assets, *args], check=True, stdout=subprocess.DEVNULL)

    run(source, '-o', out, '--frontend', frontend, '-v', voice, '-j', str(threads),
        '--speed', '1', '--no-cover', '--export-timings')
    cp = out / '.signal.ckpt'
    plan = json.loads((cp / 'plan.json').read_text())
    if frontend == 'misaki':
        assert all('spans' in p['speech']['timing'] for p in plan['prepared'])
    starts, words = probe(out)
    run('reencode', cp, '-o', out, '--speed', '1.5')
    fast_starts, fast = probe(out)
    assert abs(starts[1] - fast_starts[1] * 1.5) < .002
    for a, b in zip(words, fast, strict=True):
        assert a['text'] == b['text']
        for field in ['start_s', 'end_s']:
            assert abs(a[field] - b[field] * 1.5) < 1e-8
    return starts, words, (out / 'signal.srt').read_bytes(), (out / 'signal.ass').read_bytes()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('export', type=Path)
    parser.add_argument('prebuilt', type=Path)
    parser.add_argument('--binary', type=Path, default=Path('target/release/lector'))
    parser.add_argument('-j', type=int, default=2)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='lector-graphs-') as temp:
        root = Path(temp)
        source = root / 'signal.epub'
        book(source, SIGNAL)
        for voice, frontend in [('bm_george', 'espeak'), ('af_heart', 'misaki')]:
            results = [compare(args.binary.resolve(), assets, source, root / voice / str(i),
                               voice, frontend, args.j)
                       for i, assets in enumerate([args.export, args.prebuilt])]
            assert results[0] == results[1], f'graph timing disagreement for {voice} ({frontend})'
            print(f'PASS: {voice} ({frontend}), two chapters, both graphs, 1x and 1.5x', flush=True)


if __name__ == '__main__':
    main()
