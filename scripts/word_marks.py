#!/usr/bin/env python3
"""Prepare a blank onset sheet or score a Lector timing export against independent marks."""
import argparse
import csv
import json
import math
from pathlib import Path
from statistics import median


def template(words, dest):
    with dest.open('x', newline='', encoding='utf-8') as f:
        writer = csv.writer(f)
        writer.writerow(['index', 'word', 'observed_start_s'])
        writer.writerows((i, w['text'], '') for i, w in enumerate(words, 1))


def errors_ms(words, marks):
    errors = []
    last = -1.0
    with marks.open(newline='', encoding='utf-8-sig') as f:
        for i, (w, row) in enumerate(zip(words, csv.DictReader(f), strict=True), 1):
            if int(row['index']) != i or row['word'] != w['text']:
                raise ValueError(f'Different transcript at word {i}')
            if row['observed_start_s'].strip():
                t = float(row['observed_start_s'])
                if not math.isfinite(t) or t < 0 or t < last:
                    raise ValueError(f'Invalid onset at word {i}')
                last = t
                errors.append(abs(w['start_s'] - t) * 1000)
    if not errors:
        raise ValueError('No marked words')
    return sorted(errors)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('timings', type=Path, help='Lector word JSON from this exact recording and speed')
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--template', type=Path)
    mode.add_argument('--score', type=Path)
    args = parser.parse_args()
    words = json.loads(args.timings.read_text())
    if args.template:
        template(words, args.template)
    else:
        errors = errors_ms(words, args.score)
        p90 = errors[math.ceil(len(errors) * .9) - 1]
        print(f'{len(errors)}/{len(words)} words marked, absolute onset error '
              f'median {median(errors):.1f} ms, p90 {p90:.1f} ms, '
              f'{sum(e > 500 for e in errors)} over 500 ms')
