# Lector roadmap validation · 11 December 2026

**Follow-up listening decision.** After the trials below, Bella at 1.25×
with US English Misaki became the default. The measurements below used
the voices and speeds specified for each test. Independently marked word
starts remain open. No audio, source book or model weights are included
in the repository.

## Checks that ran

- Rust 1.92.0 and 1.100.1 on Linux passed formatting, Clippy with warnings
  denied, 29 regular tests and seven external-tool tests. Five Python tests
  passed. The OSV scan returned zero matches for 285 locked packages. The
  local Calibre conversion test uses a stub.
- A fresh export from the locked Python environment and the pinned prebuilt
  model both passed inference with 1, 500 and 510 content tokens. The default
  eSpeak path on the export and Misaki on the prebuilt passed interruption,
  damaged-cache, preview, re-encode and selective-regeneration smoke tests.
- [The model comparison](../scripts/compare_models.py) rendered a two-chapter
  117-word fixture through both graphs with George/eSpeak and Heart/Misaki.
  Chapter starts and word timings agreed between graphs. Re-encoding at 1.5×
  updated the managed timing files and the two graphs gave identical ASS and
  SRT files. Waveform identity was outside this check.
- On a 176-page PDF the extracted text counted 42,897 words at each depth.
  Layout alone yielded nine chapters, top-level bookmarks yielded 21 and
  two levels yielded 35. Both graphs rendered the complete 526-word preface
  with George/Misaki. Word JSON matched byte for byte at 1× and again at 1.5×.
  The full book was parsed without rendering the remaining chapters.

To repeat the automated model checks, prepare the local export, run
`just vendor-prebuilt`, then `just check-models`. The reference PDF is private.

## Short listening trial

The first chapter of the original fixture in the comparison script has 66
display words in five passages. The test used a shared Ryzen 9 3900X host,
six inference threads, separate processes with model loading included and
previously downloaded assets. Treat the numbers as observations from this
machine. The two paths produce different deliverables.

**Lector.** The installed export, George and the Rust Misaki option took 7.35 s
to produce about 25 s of audio, including extraction, synthesis, word timing,
checkpointing, M4B, ASS, JSON and SRT. Peak process RSS was about 828 MiB.
The model, one voice and tokenizer occupy 326 MB. The outputs and checkpoint
occupied 1.42 MB.

**Pocket TTS trial.** Pocket TTS 4.0.1 ran locally with the October English
[no-cloning weights and Marius preset](https://huggingface.co/kyutai/pocket-tts-without-voice-cloning/tree/a7056f505a4a8ca72d8b5fb1440071d6f1a35739/languages/english_2026-10).
Each run used a fresh process, one call per passage and the same original text.
Seeds 42, 43 and 44 took 17.40, 13.76 and 14.02 s for WAV output. Alignment
added 1.84, 2.75 and 2.45 s respectively. One attempt plus two full retries
cost 52.22 s including alignment. Peak RSS across sequential processes was
1,040 MiB. The model, preset, tokenizer, full aligner and vocabulary occupied
603 MB, excluding the Python environment. Each WAV and alignment occupied
about 1.2 MB. This path did not include final encoding, resumable rendering or
subtitle publication. It remains a development experiment.

**Timing check.** A separate local process normalized 16 kHz mono audio,
ran the full-precision [Wav2Vec2 Base 960h ONNX model](https://huggingface.co/Xenova/wav2vec2-base-960h/tree/a19f851b3d42865797e410752b4c570c871e4825)
and used CTC Viterbi alignment on the known transcript. Clock time, a.m. and
Dr. were expanded. Starts used the first character frame at 20 ms resolution.
Across 66 Lector words the median absolute difference was 72.5 ms, the
90th percentile was 100 ms and none exceeded 500 ms. These are machine
estimates. The [earlier audit](audit-2026-12-11.md) used matched greedy words,
so the two measurements are not directly comparable.

**What to listen for.** Forced alignment can produce a timestamp even for a
missing word. A separate greedy decode flagged a possible repetition around
“Mara asked” for seeds 42 and 43. Seed 44 had a different possible substitution.
The quantized recognizer produced unreliable text and was excluded. Only a
listener can adjudicate these cases. The randomized pair uses seed 42, the
first attempt, and the new Lector render with constant gain to −24 LUFS.
Score omissions, repeats, invented words and speaker changes before revealing
the identities. Use longer chapters to judge fatigue and mark word starts
independently before making a default change. See the [listening workflow](../README.md#listening-and-timing-checks).
