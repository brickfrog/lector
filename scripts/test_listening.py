import csv
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

import audition
import word_marks


class ListeningTests(unittest.TestCase):
    def test_independent_marks_require_the_same_words(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / 'observed.csv'
            words = [{'text': 'Hello,', 'start_s': .125}, {'text': 'Sam', 'start_s': .25}]
            word_marks.template(words, path)
            with self.assertRaises(FileExistsError):
                word_marks.template(words, path)
            with self.assertRaisesRegex(ValueError, 'No marked'):
                word_marks.errors_ms(words, path)
            with path.open() as f:
                rows = list(csv.reader(f))
            rows[1][2] = '0.25'
            with path.open('w', newline='') as f:
                csv.writer(f).writerows(rows)
            self.assertEqual(word_marks.errors_ms(words, path), [125.0])
            with self.assertRaisesRegex(ValueError, 'Different transcript'):
                word_marks.errors_ms(words[::-1], path)

    @unittest.skipUnless(shutil.which('ffmpeg'), 'needs FFmpeg')
    def test_match_levels_without_overwriting(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            pair = root / 'pair'
            paths = [root / 'one.wav', root / 'two.wav']
            for path, gain in zip(paths, [1, .25]):
                subprocess.run(['ffmpeg', '-loglevel', 'error', '-f', 'lavfi', '-i',
                                f'sine=frequency=440:duration=1,volume={gain}', path], check=True)
            audition.make_pair(paths, pair)
            for name in ['A', 'B']:
                loudness, peak = audition.measure(pair / f'{name}.wav')
                self.assertAlmostEqual(loudness, -24, delta=.2)
                self.assertLess(peak, -1)
            with self.assertRaises(FileExistsError):
                audition.make_pair(paths, pair)
