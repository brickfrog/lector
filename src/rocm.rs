//! Optional, persistent PyTorch backend. Only tokens and one style row go in.
//! Durations and mono float32 samples return on a bounded binary pipe.
use crate::{asset, checkpoint};
use anyhow::{ensure, Context, Result};
use std::{
    io::{Read, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
};

const WORKER: &str = include_str!("../scripts/rocm.py");

pub fn model_id() -> Result<String> {
    let manifest: serde_json::Value = serde_json::from_str(include_str!("../scripts/assets.json"))?;
    let mut identity = String::from("kokoro-rocm-v1");
    for file in manifest["rocm"]["files"]
        .as_array()
        .context("missing ROCm manifest")?
    {
        let name = file["filename"]
            .as_str()
            .context("missing model filename")?;
        let digest = checkpoint::digest(&asset(name)).context("run just setup-rocm first")?;
        ensure!(
            file["sha256"] == digest,
            "{name} differs from the pinned Kokoro model"
        );
        identity.push_str(&digest);
    }
    Ok(identity)
}

pub struct Worker(Child);

impl Worker {
    pub fn start() -> Result<Self> {
        let python = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::home_dir().map(|p| p.join(".local/share")))
            .context("cannot locate the ROCm runtime")?
            .join("lector/rocm/bin/python");
        let mut worker = Self(
            Command::new(&python)
                .args(["-I", "-u", "-c", WORKER])
                .arg(asset(""))
                .env("HF_HUB_OFFLINE", "1")
                .env("OMP_NUM_THREADS", "4")
                .env("OPENBLAS_NUM_THREADS", "1")
                .env("MIOPEN_FIND_MODE", "FAST")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .with_context(|| {
                    format!("start {} (run just setup-rocm first)", python.display())
                })?,
        );
        let mut ready = [0; 3];
        worker
            .0
            .stdout
            .as_mut()
            .unwrap()
            .read_exact(&mut ready)
            .context("ROCm worker failed to initialize, see diagnostics above")?;
        ensure!(&ready == b"OK\n", "invalid ROCm startup response");
        Ok(worker)
    }

    pub fn run(&mut self, ids: &[i64], style: &[f32]) -> Result<(Vec<f32>, Vec<i64>)> {
        let input = self.0.stdin.as_mut().unwrap();
        let mut request = serde_json::to_vec(&(ids, style))?;
        request.push(b'\n');
        input.write_all(&request)?;
        response(self.0.stdout.as_mut().unwrap(), ids.len()).context("read ROCm inference result")
    }
}

fn response(mut input: impl Read, n: usize) -> Result<(Vec<f32>, Vec<i64>)> {
    let mut size = [0; 4];
    input.read_exact(&mut size)?;
    let samples = u32::from_le_bytes(size) as usize;
    // Pinned Kokoro predicts at most 50 frames per token.
    ensure!(
        (1..=n * 50 * 600).contains(&samples),
        "invalid ROCm waveform length"
    );
    let mut bytes = vec![0; n * 8];
    input.read_exact(&mut bytes)?;
    let durations = bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|&x| i64::from_le_bytes(x))
        .collect();
    bytes.resize(samples * 4, 0);
    input.read_exact(&mut bytes)?;
    let waveform = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&x| f32::from_le_bytes(x))
        .collect();
    Ok((waveform, durations))
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framed_response_is_bounded_and_requires_complete_pcm() {
        let mut bytes = 2u32.to_le_bytes().to_vec();
        bytes.extend(1i64.to_le_bytes());
        bytes.extend(0.25f32.to_le_bytes());
        assert!(response(&bytes[..], 1).is_err());
        bytes.extend((-0.5f32).to_le_bytes());
        assert_eq!(
            response(&bytes[..], 1).unwrap(),
            (vec![0.25, -0.5], vec![1])
        );
        assert!(response(&u32::MAX.to_le_bytes()[..], 512).is_err());
    }
}
