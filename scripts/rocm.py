"""Persistent offline Kokoro worker, embedded in the Lector binary."""
import json
import os
import struct
import sys
import warnings
from pathlib import Path

# Only the framed binary protocol may go to the parent on stdout.
output = sys.stdout.buffer
sys.stdout = sys.stderr

# The gfx120X wheels omit MIOpen's optional tuning database. Keep errors
# visible and allow the caller to enable verbose kernel diagnostics.
os.environ.setdefault("MIOPEN_LOG_LEVEL", "3")
import torch
from torch import nn


def load(directory):
    if not torch.version.hip or not torch.cuda.is_available():
        raise RuntimeError("ROCm device unavailable. Check GPU support and access to /dev/kfd.")
    from kokoro import KModel

    print(f"ROCm · {torch.cuda.get_device_name(0)}", file=sys.stderr)
    torch.backends.miopen.immediate = True
    with warnings.catch_warnings():
        warnings.filterwarnings("ignore", message="dropout option adds dropout.*")
        warnings.filterwarnings("ignore", message=".*weight_norm.*deprecated.*")
        model = KModel(repo_id="hexgrad/Kokoro-82M",
                       config=str(directory / "kokoro-v1_0.json"),
                       model=str(directory / "kokoro-v1_0.pth")).eval()

    # MIOpen specializes instance norm for each new passage length. One group
    # per channel computes the same normalization without recompiling for each
    # shape. Preserve Kokoro's affine weights and epsilon.
    for name, layer in list(model.named_modules()):
        if isinstance(layer, nn.InstanceNorm1d):
            if layer.track_running_stats:
                raise ValueError("expected per-instance statistics")
            norm = nn.GroupNorm(layer.num_features, layer.num_features,
                                eps=layer.eps, affine=layer.affine)
            norm.load_state_dict(layer.state_dict())
            model.set_submodule(name, norm)
    return model.cuda().eval()


def main():
    model = load(Path(sys.argv[1]))
    output.write(b"OK\n")
    with torch.inference_mode(), nn.attention.sdpa_kernel(nn.attention.SDPBackend.MATH):
        for line in sys.stdin.buffer:
            ids, style = json.loads(line)
            tokens = torch.tensor([ids], dtype=torch.long, device="cuda")
            voice = torch.tensor([style], dtype=torch.float32, device="cuda")
            audio, durations = model.forward_with_tokens(tokens, voice, 1.0)
            if durations.shape != (len(ids),) or audio.ndim != 1:
                raise ValueError("unexpected Kokoro output shape")
            output.write(struct.pack("<I", audio.numel()))
            output.write(durations.cpu().numpy().astype("<i8", copy=False).tobytes())
            output.write(audio.cpu().numpy().astype("<f4", copy=False).tobytes())


if __name__ == "__main__":
    main()
