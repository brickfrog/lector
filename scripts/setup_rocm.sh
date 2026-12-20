#!/usr/bin/env bash
# Linux x86-64, RDNA 4 (gfx120X). Keep the runtime out of asset search paths.
set -euo pipefail
data="${XDG_DATA_HOME:-}"
if [[ "$data" != /* ]]; then data="$HOME/.local/share"; fi
venv="$data/lector/rocm"
if [[ ! -x "$venv/bin/python" ]]; then
    uv venv --python 3.13 "$venv"
fi
# Resolve the accelerator stack from AMD alone, then install Kokoro from PyPI.
uv pip install --python "$venv/bin/python" \
    --index-url https://repo.amd.com/rocm/whl/gfx120X-all/ \
    'torch==2.11.0+rocm7.13.0' 'numpy==2.4.6'
uv pip install --python "$venv/bin/python" \
    'kokoro==0.9.4' 'transformers==5.22.2' 'huggingface-hub==2.4.0'
uv pip check --python "$venv/bin/python"
python3 scripts/vendor.py --rocm
