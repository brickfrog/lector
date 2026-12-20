# lector — tasks. `just <task>` (run `just` to list).

default:
    @just --list

# build the release binary
build:
    cargo build --release --locked

# render a book to an audiobook (.m4b + .ass). usage: just render book.epub [outdir]
render book outdir=".":
    cargo run --release --locked -- {{quote(book)}} -o {{quote(outdir)}}

# install the optional AMD GPU runtime and verify Kokoro on the card
setup-rocm:
    bash scripts/setup_rocm.sh
    cargo run --release --locked -- doctor --device rocm --full

# render on an AMD GPU after setup-rocm
render-gpu book outdir=".":
    cargo run --release --locked -- {{quote(book)}} -o {{quote(outdir)}} --device rocm

# render and open the read-along player together, e.g. just read book.epub out/ rocm
read book outdir="." device="cpu":
    cargo run --release --locked -- {{quote(book)}} -o {{quote(outdir)}} --device {{quote(device)}} --listen

# play an audiobook or follow a checkpoint while it renders
listen book:
    cargo run --release --locked -- listen {{quote(book)}}

# fetch voice + tokenizer into assets/ (model: see scripts/export_dur.py)
vendor:
    bash scripts/vendor.sh

# opt in to the pinned graph and voices without the Python export
vendor-prebuilt outdir="target/prebuilt":
    python3 scripts/vendor.py --prebuilt --out {{quote(outdir)}}

# check model contracts, recovery, pronunciation edits and chapter timing
check-models exported="assets" prebuilt="target/prebuilt": build
    target/release/lector --assets {{quote(exported)}} doctor --full -v af_heart
    target/release/lector --assets {{quote(prebuilt)}} doctor --full -v af_heart
    python3 scripts/smoke.py --binary target/release/lector --assets {{quote(exported)}} --frontend espeak
    python3 scripts/smoke.py --binary target/release/lector --assets {{quote(prebuilt)}}
    python3 scripts/compare_models.py {{quote(exported)}} {{quote(prebuilt)}}

# format, lint, and regression tests
check:
    cargo fmt --check
    cargo clippy --locked --all-targets -- -D warnings
    cargo test --locked
    node --test tests/player.test.cjs
    python3 -m unittest discover -s scripts -p 'test_*.py'

# tests requiring installed external tools
check-tools:
    cargo test --locked -- --ignored

# current dependency advisories
audit:
    python3 scripts/audit.py
