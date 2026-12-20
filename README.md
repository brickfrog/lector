# lector

Turn a book into a chaptered audiobook (`.m4b`) and a word-highlighted read-along
subtitle track (`.ass`). Kokoro runs locally on the CPU by default. An optional
ROCm backend runs on supported AMD GPUs.
The default is **Bella (`af_bella`) at 1.25×** with US English pronunciation
from Misaki. Read along in your browser with `lector listen`, play both files in
mpv, or open the M4B in an audiobook player.

## Install

Requirements:

- Rust **1.92 or newer** and a native C/C++ build toolchain. Linux is the tested platform.
- `espeak-ng` and `ffmpeg` on PATH for narration and encoding.
- Poppler (`pdftotext`, `pdftohtml`, `pdfinfo`, `pdftoppm`) for PDFs, bookmarks and covers.
- Optional: Calibre's `ebook-convert` for MOBI, AZW/AZW3, FB2/FBZ, LIT, PDB, HTMLZ.
- Python 3 for asset downloads. The local export also uses [uv](https://docs.astral.sh/uv/).
  Export dependencies are locked separately from the Rust app.

On Debian/Ubuntu, install external tools with:

```sh
sudo apt-get install build-essential pkg-config libssl-dev espeak-ng ffmpeg poppler-utils
```

From this checkout:

```sh
python3 scripts/vendor.py --out assets
uv run --locked scripts/export_dur.py --out assets
cargo build --release --locked
./target/release/lector --assets assets doctor
```

The first two steps need network access. Downloads use a pinned Hugging Face
revision and verified SHA-256 hashes; each asset is replaced only after it passes
verification. The exporter pins its model revision, writes a checksum sidecar,
and validates the ONNX graph. Exporting requires several GB of available memory
and downloads a CPU PyTorch environment. The exported model is roughly 326 MB.
CPU narration runs without Python after setup.

### Optional prebuilt model

To skip PyTorch and the export, download the pinned timestamped FP32 Kokoro
graph and the same tokenizer and voices. Use a separate directory to leave an
existing export intact. The downloader refuses to replace a different graph.

```sh
python3 scripts/vendor.py --prebuilt --out target/prebuilt
cargo build --release --locked
export LECTOR_ASSETS="$PWD/target/prebuilt"
./target/release/lector doctor --full
```

Both model types use the local name `kokoro_dur.onnx`. Lector detects their
input and output types, converts timestamp estimates to integer frames where
needed and checks the frame count against every waveform. `doctor --full`
adds actual 1-, 500- and 510-token inference tests. For a permanent installation,
choose an asset directory outside Cargo's disposable `target/` directory.

This is a Rust executable plus model assets and external tools, not a standalone
static distribution. The `ort` build downloads its matching native ONNX Runtime
by default; building may therefore require network access even with `--locked`.

Asset directory discovery, in order:

1. `--assets DIR`, then `LECTOR_ASSETS`.
2. `./assets` in the current directory.
3. An `assets` directory beside the executable.
4. `$XDG_DATA_HOME/lector/assets`, or `$HOME/.local/share/lector/assets`.

Select one complete asset directory; files are never mixed across directories.
For an installed binary, set `LECTOR_ASSETS` to an absolute path. `doctor` checks
external tools, pinned companion asset hashes, and actual model inference.
Custom compatible voices are allowed; their names use letters, digits and `_`.

### Optional AMD GPU acceleration

The supplied setup targets Linux x86-64 and AMD RDNA 4 (gfx120X), tested on a
Radeon RX 9060 XT. It requires `uv`, access to the GPU and `/dev/kfd`, and
about 7 GB for the Python 3.13 environment in `$XDG_DATA_HOME/lector/rocm`
(default `~/.local/share/lector/rocm`), plus model weights and download caches.

```sh
just setup-rocm                       # one time, includes real inference checks
just read book.epub out/ rocm         # render and open the player together
just render-gpu book.epub out/        # render without opening the player
lector doctor --device rocm --full
lector preview book.epub --device rocm -o samples/
lector book.epub --device rocm -o out/ --listen
```

Setup downloads the AMD PyTorch runtime, pinned Kokoro weights, tokenizer and
voices. The ROCm path needs no ONNX export. One offline Python worker stays
loaded for the render. Lector still handles pronunciation, timing, recovery
and encoding. GPU initialization takes a few seconds, so the CPU can be faster
for short previews. A GPU error stops the render. Resume with the same device
and command. Use separate output directories when comparing backends, since
each has its own checkpoint identity. The `-j` thread option applies to CPU
inference only.

## Read, inspect, and preview

```sh
lector book.epub --dry-run                    # chapters and estimated duration
lector inspect book.epub                     # extracted narration text
lector inspect book.epub -o extracted.txt
lector preview book.epub -o out/              # first 85 words, roughly 25 seconds
lector preview book.epub --chapters 3 --words 120 -v af_heart -o out/
lector preview book.epub --chapters 3 --words 120 --dry-run
lector book.pdf --pdf-outline-depth 2 --dry-run
lector book.epub -o out/ --chapters 2-12 --exclude-chapters 6
lector listen out/book.m4b
mpv --sub-file=out/book.ass out/book.m4b
```

Chapter numbers refer to the **full book's** `--dry-run` listing, starting at 1.
Selections accept comma-separated numbers and inclusive ranges; exclusions are
applied after inclusions. Use them to omit front matter, appendices, or unwanted
sections. Preview and its dry run apply the same word budget and preserve the
original chapter numbers. A preview uses `<book>-preview-<voice>-<fingerprint>`
so different voices, excerpts and pronunciations can coexist.

EPUB extraction follows spine order, uses EPUB3 navigation or EPUB2 NCX chapter
boundaries, and falls back to headings when no navigation target resolves in a resource.
Lists, tables, blockquotes and plain containers are included. Navigation pages,
scripts and explicitly hidden/ARIA-hidden elements are skipped; CSS visibility
rules are not evaluated. Navigation labels mark chapters without being narrated
again. Inspect the extracted text before a long render.

PDF extraction uses Poppler word boxes and top-level bookmarks. Set
`--pdf-outline-depth 2` to include the next level, or `0` for layout only.
The first bookmark on each page wins. Without `pdftohtml` or at least two
distinct usable destinations, Lector uses layout-based headings. Extraction
can misread columns or remove small text. Scanned PDFs need OCR elsewhere first.
EPUB is preferable when available. Calibre conversions use private temporary
directories, cleaned up on success or failure. Converted-book cover art is not
currently retained.

## Listen in your browser

Use `just read book.epub out/` for CPU or `just read book.epub out/ rocm` for
GPU playback during rendering. The equivalent CLI option is `--listen`. Add
`--no-open` to print the URL without launching a browser. The player remains
available after encoding. Closing the tab lets the render continue. Ctrl+C
stops the combined command, including any unfinished render.

To listen in a separate process, run `just listen out/.book.ckpt` as soon as
the renderer prints the checkpoint path. The player waits for the first
passage, checks for updates every few seconds, and adds chapters and words as
they become available. It can seek anywhere in the verified audio. At the
current end, playback waits and continues automatically as more audio arrives.
Press Pause to cancel that wait. Restart an interrupted render with its
original command to continue adding audio. Older, unversioned checkpoints
must be complete before playback.

```sh
lector listen out/book.m4b
lector listen out/.book.ckpt
lector listen out/book.m4b --no-open --port 8765
lector listen old/chapter.mp3 --timings old/chapter.json --encoded-speed 1.25
```

From this checkout, `just listen out/book.m4b` builds and launches the player.
Lector prints a temporary URL and opens it in your browser. It serves
one book on `127.0.0.1` using an available port. Keep the command running while
listening. Press Ctrl+C to stop it. Use `--no-open` to just print the URL.
The page and controls are built into the binary and work offline.

Click a word to play from there, choose a chapter or drag the timeline.
Space toggles playback and the left and right arrows skip 15 seconds when the
page has focus. Speed changes keep your place. On first play, new Lector M4Bs
start at their encoded speed. For older files, specify the original render
speed with `--encoded-speed` so that speed labels are accurate.

**Automatic bookmarks** save your position and chosen speed about every five
seconds during playback, on pause, after seeking and on speed changes. The
player also tries to save when you leave the tab. Reopen the book with
`lector listen` and press Play to continue. Choose **Start over** to return to
the beginning. Finishing a book resets its position and keeps your speed.

Bookmarks live in `$XDG_STATE_HOME/lector/bookmarks/` (by default,
`~/.local/state/lector/bookmarks/`). Lector uses a hash of the title, author
and timed words as the filename. A checkpoint and an export with matching
text share a bookmark even if their audio runs at different speeds. The file
stores only your position relative to the words and your preferred speed.

For M4B, M4A, MP3 and WAV recordings, Lector uses `ffprobe` (part of FFmpeg)
and looks for matching word timings beside the audio, first `.json`, then
Lector's `.ass`. Use `--timings` to select a different file from the same render.
The browser must support the audio codec. Alternatively, open a
checkpoint to stream the original PCM as WAV. Standalone checkpoints start at
1.25× and `--listen` uses the selected render speed on first play. This requires
neither FFmpeg nor the model. For checkpoints over the WAV size limit (about
25 hours of original audio), use the M4B.

## Voices and pronunciation

```sh
lector voices
lector book.epub -o out/                       # Bella at 1.25×
lector book.epub -o george/ -v bm_george -s 1  # George at 1× with eSpeak
lector book.epub -o heart/ -v af_heart
lector book.epub -o custom/ -v bm_george --pronunciations names.json
lector preview book.epub --frontend misaki --chapters 3 -v bm_george -o out/
```

A pronunciation file is a JSON object of **case-sensitive single words** to
spoken replacements:

```json
{"Ada": "Ay dah", "API": "A P I"}
```

Surrounding punctuation is preserved, and subtitles retain the original spelling.
Voice prefixes infer the eSpeak language (`a` = en-us, `b` = en-gb, etc.).
Use `--lang` to override the accent.
English is the tested path. Other languages depend on eSpeak's phonemes matching
the model vocabulary and may need additional language-specific processing.

Bella in US English uses Misaki by default. Other voice and language combinations
default to eSpeak. Use `--frontend espeak` or `--frontend misaki` to override
the choice. eSpeak uses UTF-8 input and estimates word timing from phoneme
weights. Misaki supports `en-gb` and `en-us` and maps display words to model
token ranges, including multiword replacements and clock times. Unfamiliar words can use
system eSpeak. If boundaries are ambiguous, Lector warns and uses eSpeak
estimates for that passage. Unsupported model symbols produce warnings.

Both paths plan headings and paragraphs separately, pack complete sentences
within 510 model tokens and split long sentences at clauses or word boundaries.
Common scene separators produce a short pause. Timing comes from model
durations and can differ from audible word starts.

## Output and reuse

```sh
lector book.epub -o out/ --bitrate 96 --export-timings
lector reencode out/.book.ckpt -o faster/ --speed 1.5 --export-timings
```

`--export-timings` adds word-level JSON and grouped SRT subtitles. ASS remains the
word-highlighted format. `--line-words`, `--sub-font`, and `--sub-size` control ASS
layout. Line word count also controls SRT grouping. Renders, previews and
`reencode` default to 1.25×. Use `--speed 1` for the original speed, or choose
a value from 0.25 to 4.0. FFmpeg applies pitch-preserving tempo changes to the
original recording. Chapters and subtitles use the same scaled timeline.
Subtitle lines end at chapter boundaries and long pauses.

Once exported, the JSON and SRT are refreshed on every render or re-encode
to the same destination, even without `--export-timings`. Keep the hidden
`.<book>.timings` receipt alongside them. Lector stops before overwriting
edited or unrecognized timing files, including exports from older versions.
Move them aside or use a separate destination.

Checkpoints are **kept by default** so `reencode` can change speed, bitrate and
subtitle settings without loading a model, running eSpeak, or reopening the book.
It regenerates chapter timestamps from saved boundaries and reuses cached cover
art if available. An incomplete checkpoint must first be resumed with the original
render command. Use `--discard-checkpoint` to remove the cache after successful
encoding; the older `--keep-checkpoint` flag remains accepted.

The cache stores plaintext narration, spoken replacements, phonemes, timing
guides, chapter and paragraph positions, and 24 kHz mono 16-bit PCM
(about **173 MB per hour**). Plan disk space accordingly.

### Correct a pronunciation

```sh
lector book.epub -o first/ --frontend misaki --pronunciations names.json
lector units first/.book.ckpt
# Edit names.json, then render to a new destination.
lector book.epub -o revised/ --frontend misaki --pronunciations names.json \
  --reuse-from first/.book.ckpt
```

`units` lists 1-based passage numbers, chapter, paragraph, first word and
timing method. `--reuse-from` validates a completed current checkpoint, copies
matching audio and timings, and synthesizes changed passages. The source stays
intact. Keep the model, tokenizer, voice, language, frontend and eSpeak version
the same. Add `--regenerate-units 2,7-9` to force specific **destination**
passages through synthesis. Editing a long passage may change numbering.
To resume an interrupted revision, repeat its original command.

## Recovery and security

Re-run the same command to resume. The checkpoint identifies the book, voice,
model, tokenizer, eSpeak version, chapter selection, preview limit and pronunciation
file. Changed inputs are rejected instead of mixing old and new narration. Move the
checkpoint aside or choose another output directory to start over. Version 4
changes speech preparation and voice indexing. Completed legacy checkpoints
can still be passed to `reencode` after structural and word checks. Legacy
checkpoints cannot resume or supply individual passages.

A per-output lock excludes concurrent writers. Audio is synced before a journal
record commits it. New records bind each unit to the plan hash, unit number,
sample offset and audio checksum. Only a matching render can discard a torn
tail after validating the committed prefix. Missing plans with existing data,
audio without committed timings and corrupt records stop recovery and preserve
the files. Re-encoding never repairs or writes into the checkpoint. Filesystem
and storage hardware must honor sync operations for power-loss durability.

FFmpeg failure is an error with diagnostics; no silent WAV fallback occurs, and
the expensive checkpoint stays available. Encoding happens in a temporary file.
Finished artifacts are replaced atomically **per file**, not as a multi-file
transaction; a publication error can be retried from the checkpoint. A successful
render/re-encode replaces existing output files with the same name. Different
filenames can normalize to the same ASCII output slug, so use separate output
directories when necessary.

Book text is sent to eSpeak through stdin, never as command-line options. EPUB
preflight limits archives to 10,000 entries, 64 MiB per decompressed entry,
512 MiB decompressed total and 1 GiB compressed. External parsers and model
runtimes are not sandboxed by Lector; keep Poppler, Calibre, FFmpeg and eSpeak
updated when handling untrusted inputs.

See the [roadmap validation results](docs/validation-2026-12-11.md) for the
model checks, listening trial and remaining manual checks.

## Development

The player tests use Node.js 20 or newer and its built-in test runner.

```sh
just check                # format, strict Clippy, Rust, player and Python tests
just check-tools          # tests requiring eSpeak/FFmpeg/Poppler
just audit                # scan locked Rust + Python packages against OSV
just vendor-prebuilt      # install additional model under target/prebuilt/
just check-models         # compare assets/ and target/prebuilt/
python3 scripts/smoke.py --binary target/release/lector --assets assets --device rocm
```

CI runs these checks on stable Rust and Rust 1.92, plus `cargo audit` and a weekly
advisory scan covering both the Rust application and Python exporter.
The model and voice files are not committed. Tests that exercise the real model
can be run with `python3 scripts/smoke.py --assets assets` after `cargo build`.
The weekly and manually dispatched workflows also build both model types,
exercise recovery and reuse, and compare word, chapter and subtitle timelines
for two voices on the same two-chapter fixture at 1× and 1.5×.

### Listening and timing checks

Use two readings of identical text and a fresh listening directory. The
audition tool applies constant gain to reach a shared loudness target with
peak headroom, randomizes A/B, strips metadata and verifies both WAVs.
It accepts Lector's unencoded `audio.s16` or audio files readable by FFmpeg.

```sh
python3 scripts/audition.py first/.book.ckpt/audio.s16 challenger.wav -o target/listen
python3 scripts/word_marks.py out/book.json --template target/onsets.csv
# Mark audible starts in seconds on the exact recording at its exported speed.
python3 scripts/word_marks.py out/book.json --score target/onsets.csv
```

Record skips, repeats, invented words, voice changes and fatigue in
`scores.csv` before opening `reveal.txt`. For timing checks, leave uncertain
onsets blank and keep all rows in order. The report includes marked coverage,
median and 90th percentile absolute errors and the count above 500 ms.

- `src/`: source extraction, planning, synthesis, checkpointing, timing and output.
- `scripts/assets.json`: pinned companion asset manifest.
- `scripts/export_dur.py` and its lockfile: one-time duration-aware model export.
- `tests/`: CLI fixtures, extraction, encoding and failure-path regressions.
