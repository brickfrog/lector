//! Both supported Kokoro graphs produce 24 kHz mono audio and per-token durations.
use crate::{asset, checkpoint, rocm};
use anyhow::{anyhow, ensure, Result};
use ort::session::{builder::GraphOptimizationLevel, Session};
use ort::value::{Outlet, Tensor, TensorElementType as Type};
use std::path::Path;

fn oe<E: std::fmt::Display>(e: E) -> anyhow::Error {
    anyhow!("ort: {e}")
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Graph {
    Export,
    Timestamped,
}

fn has(ports: &[Outlet], name: &str, kind: Type) -> bool {
    ports
        .iter()
        .any(|p| p.name() == name && p.dtype().tensor_type() == Some(kind))
}

impl Graph {
    fn detect(session: &Session) -> Result<Self> {
        let inputs = session.inputs();
        let outputs = session.outputs();
        ensure!(
            inputs.len() == 3
                && has(inputs, "input_ids", Type::Int64)
                && has(inputs, "style", Type::Float32)
                && has(outputs, "waveform", Type::Float32),
            "invalid Kokoro model inputs or waveform"
        );
        if has(inputs, "speed", Type::Int32) && has(outputs, "duration", Type::Int64) {
            Ok(Self::Export)
        } else if has(inputs, "speed", Type::Float32) && has(outputs, "durations", Type::Float32) {
            Ok(Self::Timestamped)
        } else {
            anyhow::bail!("unsupported speed/duration contract; use scripts/vendor.py --prebuilt or scripts/export_dur.py")
        }
    }
}

#[derive(Debug, Clone, Copy, clap::ValueEnum, PartialEq)]
pub enum Device {
    Cpu,
    #[value(alias = "gpu")]
    Rocm,
}

impl Device {
    pub fn model_id(self) -> Result<String> {
        match self {
            Self::Cpu => checkpoint::digest(&asset("kokoro_dur.onnx")),
            Self::Rocm => rocm::model_id(),
        }
    }
}

struct Onnx {
    session: Session,
    graph: Graph,
}

enum Backend {
    Cpu(Box<Onnx>),
    Rocm(rocm::Worker),
}

pub struct Synth {
    backend: Backend,
    voice: Vec<f32>,
}

fn style_offset(tokens: usize) -> Result<usize> {
    ensure!(
        (1..=510).contains(&tokens),
        "expected 1–510 content tokens, got {tokens}"
    );
    Ok((tokens - 1) * 256)
}

fn frames(raw: &[f32]) -> Result<Vec<i64>> {
    raw.iter()
        .map(|x| {
            ensure!(x.is_finite() && *x >= 0., "non-finite or negative duration");
            Ok(x.round_ties_even().max(1.) as i64)
        })
        .collect()
}

fn validate(wav: &[f32], dur: &[i64], n: usize) -> Result<()> {
    let count = dur.iter().try_fold(0i64, |sum, d| sum.checked_add(*d));
    ensure!(
        !wav.is_empty()
            && wav.iter().all(|x| x.is_finite())
            && dur.len() == n
            && dur.iter().all(|x| *x > 0)
            && count.and_then(|v| v.checked_mul(600)) == Some(wav.len() as i64),
        "model returned invalid audio or durations (expected 600 samples per frame)"
    );
    Ok(())
}

impl Synth {
    pub fn new(device: Device, voice_bin: &Path, threads: usize) -> Result<Self> {
        let bytes = std::fs::read(voice_bin)?;
        ensure!(
            bytes.len() == 510 * 256 * 4,
            "voice must contain 510 × 256 float32 values (got {} bytes)",
            bytes.len()
        );
        let voice: Vec<_> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect();
        ensure!(
            voice.iter().all(|v| v.is_finite()),
            "voice contains non-finite values"
        );
        let backend = match device {
            Device::Cpu => Backend::Cpu(Box::new(Onnx::new(&asset("kokoro_dur.onnx"), threads)?)),
            Device::Rocm => Backend::Rocm(rocm::Worker::start()?),
        };
        Ok(Self { backend, voice })
    }

    pub fn graph(&self) -> Option<Graph> {
        match &self.backend {
            Backend::Cpu(cpu) => Some(cpu.graph),
            Backend::Rocm(_) => None,
        }
    }

    pub fn run(&mut self, tokens: Vec<i64>) -> Result<(Vec<f32>, Vec<i64>)> {
        let off = style_offset(tokens.len())?;
        let n = tokens.len() + 2;
        let mut ids = Vec::with_capacity(n);
        ids.push(0);
        ids.extend(tokens);
        ids.push(0);
        let style = &self.voice[off..off + 256];
        let (wave, dur) = match &mut self.backend {
            Backend::Cpu(cpu) => cpu.run(ids, style)?,
            Backend::Rocm(worker) => worker.run(&ids, style)?,
        };
        validate(&wave, &dur, n)?;
        Ok((wave, dur))
    }
}

impl Onnx {
    fn new(model: &Path, threads: usize) -> Result<Self> {
        let environment = ort::init().with_name("lector").build().map_err(oe)?;
        let session = Session::builder(&environment)
            .map_err(oe)?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(oe)?
            .with_intra_threads(threads)
            .map_err(oe)?
            .commit_from_file(model)
            .map_err(oe)?;
        let graph = Graph::detect(&session)?;
        Ok(Self { session, graph })
    }

    fn run(&mut self, ids: Vec<i64>, style: &[f32]) -> Result<(Vec<f32>, Vec<i64>)> {
        let n = ids.len();
        let input = Tensor::from_array(([1, n], ids)).map_err(oe)?;
        let style = Tensor::from_array(([1, 256], style.to_vec())).map_err(oe)?;
        let speed = match self.graph {
            Graph::Export => Tensor::from_array(([1], vec![1i32])).map_err(oe)?.upcast(),
            Graph::Timestamped => Tensor::from_array(([1], vec![1f32])).map_err(oe)?.upcast(),
        };
        let outputs = self
            .session
            .run(ort::inputs! {"input_ids"=>input,"style"=>style,"speed"=>speed})
            .map_err(oe)?;
        let (shape, wav) = outputs["waveform"]
            .try_extract_tensor::<f32>()
            .map_err(oe)?;
        ensure!(matches!(&shape[..], [_] | [1, _]), "expected mono waveform");
        let dur = match self.graph {
            Graph::Export => {
                let (shape, raw) = outputs["duration"]
                    .try_extract_tensor::<i64>()
                    .map_err(oe)?;
                ensure!(shape[..] == [n as i64], "expected one duration vector");
                raw.to_vec()
            }
            Graph::Timestamped => {
                let (shape, raw) = outputs["durations"]
                    .try_extract_tensor::<f32>()
                    .map_err(oe)?;
                ensure!(
                    shape[..] == [1, n as i64],
                    "expected one batch of duration estimates"
                );
                frames(raw)?
            }
        };
        Ok((wav.to_vec(), dur))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn voice_rows_exclude_special_tokens() {
        assert_eq!(style_offset(1).unwrap(), 0);
        assert_eq!(style_offset(500).unwrap(), 499 * 256);
        assert_eq!(style_offset(510).unwrap(), 509 * 256);
        assert!(style_offset(0).is_err() && style_offset(511).is_err());
    }
    #[test]
    fn round_before_summing_frames() {
        assert_eq!(frames(&[0., 0.4, 1.5, 2.5, 3.6]).unwrap(), [1, 1, 2, 2, 4]);
        for bad in [-1., f32::NAN, f32::INFINITY] {
            assert!(frames(&[bad]).is_err())
        }
        assert!(validate(&[0.; 1800], &[1, 1, 1], 3).is_ok());
        assert!(validate(&[0.; 1800], &[1, 1, 2], 3).is_err());
        assert!(validate(&[0.; 1800], &[1, 2], 3).is_err());
        assert!(validate(&[0.; 1800], &[i64::MAX, 1, 2], 3).is_err());
    }
}
