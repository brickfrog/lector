# lector — tasks. `just <task>` (run `just` to list).

default:
    @just --list

# build the release binary
build:
    cargo build --release --locked

# render a book to an audiobook (.m4b + .ass). usage: just render book.epub [outdir]
render book outdir=".":
    cargo run --release --locked -- {{quote(book)}} -o {{quote(outdir)}}

# open a rendered audiobook or completed checkpoint in the local player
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
    python3 -m unittest discover -s scripts -p 'test_*.py'

# tests requiring installed external tools
check-tools:
    cargo test --locked -- --ignored

# current dependency advisories
audit:
    python3 scripts/audit.py
