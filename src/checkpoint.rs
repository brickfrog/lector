//! Durable render records: audio is synced before its corresponding journal record.
use crate::{plan::Plan, timing::Timed, SR};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

pub fn digest(path: &Path) -> Result<String> {
    let mut input = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut hash = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    Ok(())
}

pub fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    let parent = path.parent().context("output has no parent directory")?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    sync_dir(parent)
}

/// Keep this handle alive until publication and checkpoint cleanup have finished.
/// The lock file is deliberately retained: unlinking it creates an inode race.
pub fn lock(path: &Path) -> Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    f.try_lock()
        .with_context(|| format!("another render holds {}", path.display()))?;
    Ok(f)
}

pub fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[derive(Serialize, Deserialize)]
pub struct Rec {
    pub samples: usize,
    pub timed: Vec<Timed>,
    #[serde(default)]
    commit: Option<Commit>,
}

#[derive(Serialize, Deserialize)]
struct Commit {
    plan: String,
    index: usize,
    offset: u64,
    pcm_sha256: String,
}

fn length(path: &Path) -> Result<u64> {
    match fs::metadata(path) {
        Ok(meta) => Ok(meta.len()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e.into()),
    }
}

pub fn require_fresh(dir: &Path) -> Result<()> {
    for name in ["audio.s16", "timed.jsonl"] {
        anyhow::ensure!(length(&dir.join(name))? == 0,
            "checkpoint plan missing but {name} contains data; preserve the checkpoint and use a fresh output directory");
    }
    Ok(())
}

/// Inspect the entire committed prefix before changing either file. Re-encoding
/// and reuse only call complete(), which never repairs or opens files for writing.
struct Snapshot {
    records: Vec<Rec>,
    log_end: u64,
    audio_end: u64,
    dirty: bool,
}

/// Position immediately after the last verified newline and its PCM. A reader
/// can poll pinned files while the writer appends. Never adopt a partial line
/// or advance past any failed check, even when several units arrive at once.
#[derive(Default)]
pub struct Cursor {
    pub units: usize,
    pub samples: u64,
    log_end: u64,
}

impl Cursor {
    pub fn poll(
        &mut self,
        plan: &Plan,
        digest: &str,
        log: &mut File,
        mut audio: Option<&mut File>,
    ) -> Result<Vec<Rec>> {
        log.seek(SeekFrom::Start(self.log_end))?;
        if let Some(file) = audio.as_mut() {
            file.seek(SeekFrom::Start(self.samples * 2))?;
        }
        let mut input = BufReader::new(log);
        let mut records = Vec::new();
        let mut log_end = self.log_end;
        let mut samples = self.samples;
        let mut line = Vec::new();
        loop {
            line.clear();
            if input.read_until(b'\n', &mut line)? == 0 || line.last() != Some(&b'\n') {
                break;
            }
            let record: Rec =
                serde_json::from_slice(&line).context("corrupt committed checkpoint record")?;
            let i = self.units + records.len();
            let text = plan
                .units
                .get(i)
                .context("checkpoint has more records than planned units")?;
            anyhow::ensure!(record.samples > 0, "checkpoint contains empty audio");
            let end = samples
                .checked_add(record.samples as u64)
                .context("checkpoint sample count overflow")?;
            let pcm = audio
                .as_deref_mut()
                .context("checkpoint audio missing or shorter than committed timings")?;
            anyhow::ensure!(end <= pcm.metadata()?.len() / 2,
                "checkpoint inconsistent: audio missing or shorter than committed timings; preserve it for recovery");
            match &record.commit {
                Some(c) if plan.is_current() => {
                    anyhow::ensure!(
                        c.plan == digest && c.index == i && c.offset == samples,
                        "checkpoint record {} does not match the plan, index or sample offset",
                        i + 1
                    );
                    let mut sha = Sha256::new();
                    let mut reader = pcm.take((end - samples) * 2);
                    std::io::copy(&mut reader, &mut sha)?;
                    anyhow::ensure!(
                        reader.limit() == 0 && format!("{:x}", sha.finalize()) == c.pcm_sha256,
                        "checkpoint audio checksum mismatch at unit {}",
                        i + 1
                    );
                }
                None if !plan.is_current() => {}
                _ => bail!("checkpoint journal format does not match the plan"),
            }
            let pause = plan.is_pause(i);
            anyhow::ensure!(
                if pause {
                    record.timed.is_empty()
                } else {
                    text.split_whitespace()
                        .eq(record.timed.iter().map(|w| w.text.as_str()))
                },
                "checkpoint words do not match unit {}",
                i + 1
            );
            let duration = record.samples as f64 / SR as f64;
            let mut last_end = 0.0;
            for t in &record.timed {
                anyhow::ensure!(
                    t.start_s.is_finite()
                        && t.end_s.is_finite()
                        && t.start_s >= last_end
                        && t.end_s >= t.start_s
                        && t.end_s <= duration + 0.000001,
                    "checkpoint contains invalid word timing"
                );
                last_end = t.end_s;
            }
            samples = end;
            log_end += line.len() as u64;
            records.push(record);
        }
        self.units += records.len();
        self.samples = samples;
        self.log_end = log_end;
        Ok(records)
    }
}

fn inspect(dir: &Path, plan: &Plan, digest: &str) -> Result<Snapshot> {
    plan.validate()?;
    let log = dir.join("timed.jsonl");
    let pcm = dir.join("audio.s16");
    let actual = length(&pcm)?;
    let mut cursor = Cursor::default();
    let records = if log.try_exists()? {
        let mut audio = if actual > 0 {
            Some(File::open(&pcm)?)
        } else {
            None
        };
        cursor.poll(plan, digest, &mut File::open(&log)?, audio.as_mut())?
    } else {
        vec![]
    };
    let Cursor {
        samples, log_end, ..
    } = cursor;
    anyhow::ensure!(actual == 0 || !records.is_empty(),
        "checkpoint has audio but no committed journal records; files preserved, use a fresh output directory");
    let audio_end = samples * 2;
    Ok(Snapshot {
        records,
        log_end,
        audio_end,
        dirty: actual != audio_end || length(&log)? != log_end,
    })
}

pub fn complete(dir: &Path, plan: &Plan) -> Result<Vec<Rec>> {
    let snapshot = inspect(dir, plan, &digest(&dir.join("plan.json"))?)?;
    anyhow::ensure!(
        !snapshot.dirty && snapshot.records.len() == plan.units.len(),
        "checkpoint is incomplete or has an uncommitted tail; resume the original render first"
    );
    Ok(snapshot.records)
}

pub struct Journal {
    pcm: File,
    log: File,
    plan: String,
    pub next: usize,
    pub samples: u64,
}

impl Journal {
    pub fn resume(dir: &Path, plan: &Plan) -> Result<Self> {
        anyhow::ensure!(plan.is_current(), "legacy checkpoints are read-only");
        let id = digest(&dir.join("plan.json"))?;
        let snapshot = inspect(dir, plan, &id)?;
        let open = |name: &str| {
            OpenOptions::new()
                .append(true)
                .create(true)
                .open(dir.join(name))
        };
        let pcm = open("audio.s16")?;
        let log = open("timed.jsonl")?;
        if snapshot.dirty {
            log.set_len(snapshot.log_end)?;
            log.sync_all()?;
            pcm.set_len(snapshot.audio_end)?;
            pcm.sync_all()?;
        }
        sync_dir(dir)?;
        Ok(Self {
            pcm,
            log,
            plan: id,
            next: snapshot.records.len(),
            samples: snapshot.audio_end / 2,
        })
    }

    pub fn append(&mut self, bytes: &[u8], timed: Vec<Timed>) -> Result<()> {
        anyhow::ensure!(
            !bytes.is_empty() && bytes.len().is_multiple_of(2),
            "invalid PCM"
        );
        let record = Rec {
            samples: bytes.len() / 2,
            timed,
            commit: Some(Commit {
                plan: self.plan.clone(),
                index: self.next,
                offset: self.samples,
                pcm_sha256: hash(bytes),
            }),
        };
        self.pcm.write_all(bytes)?;
        self.pcm.sync_data()?;
        writeln!(self.log, "{}", serde_json::to_string(&record)?)?;
        self.log.sync_data()?;
        self.samples += record.samples as u64;
        self.next += 1;
        Ok(())
    }
}

/// A separately locked source for selective regeneration. Never modify the
/// source checkpoint, even if the destination render fails midway.
pub struct Reuse {
    _lock: File,
    audio: File,
    records: std::collections::HashMap<String, Rec>,
}

impl Reuse {
    pub fn open(path: &Path, engine: &str) -> Result<Self> {
        let path = fs::canonicalize(path)?;
        let (parent, slug) = location(&path)?;
        let guard = lock(&parent.join(format!(".{slug}.lock")))?;
        let old: Plan = serde_json::from_slice(&fs::read(path.join("plan.json"))?)?;
        anyhow::ensure!(
            old.is_current() && old.engine == engine,
            "reuse requires the same model, voice, language and frontend on a current checkpoint"
        );
        let mut records = std::collections::HashMap::new();
        for (i, r) in complete(&path, &old)?.into_iter().enumerate() {
            records.insert(old.unit_key(i)?, r);
        }
        Ok(Self {
            _lock: guard,
            audio: File::open(path.join("audio.s16"))?,
            records,
        })
    }

    pub fn copy(&mut self, key: &str, journal: &mut Journal) -> Result<bool> {
        use std::io::{Seek, SeekFrom};
        let Some(rec) = self.records.get(key) else {
            return Ok(false);
        };
        let c = rec.commit.as_ref().context("missing reuse binding")?;
        self.audio.seek(SeekFrom::Start(c.offset * 2))?;
        let mut bytes = vec![0u8; rec.samples * 2];
        self.audio.read_exact(&mut bytes)?;
        anyhow::ensure!(
            hash(&bytes) == c.pcm_sha256,
            "reuse audio changed while reading"
        );
        journal.append(&bytes, rec.timed.clone())?;
        Ok(true)
    }
}

pub fn location(path: &Path) -> Result<(&Path, &str)> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .context("invalid checkpoint name")?;
    let slug = name
        .strip_prefix('.')
        .and_then(|s| s.strip_suffix(".ckpt"))
        .filter(|s| !s.is_empty())
        .context("expected .<book>.ckpt directory")?;
    Ok((path.parent().context("checkpoint has no parent")?, slug))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_plan_never_adopts_data() {
        for name in ["timed.jsonl", "audio.s16"] {
            let d = tempfile::tempdir().unwrap();
            require_fresh(d.path()).unwrap();
            fs::write(d.path().join(name), b"old").unwrap();
            assert!(require_fresh(d.path()).is_err());
            assert_eq!(fs::read(d.path().join(name)).unwrap(), b"old");
        }
    }
    #[test]
    fn lock_excludes_second_writer() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("lock");
        let first = lock(&p).unwrap();
        assert!(lock(&p).is_err());
        drop(first);
        assert!(lock(&p).is_ok());
    }
    #[test]
    fn atomic_replacement_and_fingerprint() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("plan");
        atomic_write(&p, b"first").unwrap();
        let old = digest(&p).unwrap();
        atomic_write(&p, b"second").unwrap();
        assert_ne!(old, digest(&p).unwrap());
        assert_eq!(fs::read(p).unwrap(), b"second");
    }

    fn fixture(dir: &Path) -> Plan {
        let data = serde_json::json!({
            "version": 4, "engine":"test", "frontend":"misaki",
            "units":["Hi"], "chapters":[[0,"Intro"]],
            "prepared":[{"chapter":1,"paragraph":1,"first_word":1,
                "speech":{"spoken":["Hi"],"phonemes":"a","timing":{"spans":[[0,1]]}}}]
        });
        fs::write(dir.join("plan.json"), data.to_string()).unwrap();
        let plan = serde_json::from_value(data).unwrap();
        Journal::resume(dir, &plan)
            .unwrap()
            .append(
                &[0; 20],
                vec![Timed {
                    text: "Hi".into(),
                    start_s: 0.0,
                    end_s: 0.0002,
                }],
            )
            .unwrap();
        plan
    }

    #[test]
    fn only_resume_repairs_uncommitted_tails() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let plan = fixture(dir);
        let pcm = dir.join("audio.s16");
        let log = dir.join("timed.jsonl");
        let original = fs::read(&log).unwrap();
        fs::write(&pcm, [0; 33]).unwrap();
        fs::write(&log, [original.as_slice(), br#"{"samples":"#].concat()).unwrap();
        assert!(complete(dir, &plan).is_err());
        assert_eq!(length(&pcm).unwrap(), 33);
        assert!(length(&log).unwrap() > original.len() as u64);
        let journal = Journal::resume(dir, &plan).unwrap();
        assert_eq!((journal.next, journal.samples), (1, 10));
        assert_eq!(fs::read(&log).unwrap(), original);
        assert_eq!(length(&pcm).unwrap(), 20);
        assert_eq!(complete(dir, &plan).unwrap().len(), 1);
    }

    #[test]
    fn refuse_corruption_before_repairing_a_tail() {
        for damage in [
            "plan",
            "index",
            "offset",
            "words",
            "audio",
            "missing",
            "empty",
            "malformed",
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let plan = fixture(dir);
            let pcm = dir.join("audio.s16");
            let log = dir.join("timed.jsonl");
            fs::write(&pcm, [0; 21]).unwrap();
            match damage {
                "plan" => fs::write(dir.join("plan.json"), b"{}").unwrap(),
                "audio" => fs::write(&pcm, [1; 21]).unwrap(),
                "missing" => fs::remove_file(&log).unwrap(),
                "empty" => fs::write(&log, b"").unwrap(),
                "malformed" => fs::write(&log, b"{bad}\n").unwrap(),
                field => {
                    let mut r: serde_json::Value =
                        serde_json::from_slice(&fs::read(&log).unwrap()).unwrap();
                    if field == "words" {
                        r["timed"][0]["text"] = "wrong".into();
                    } else {
                        r["commit"][field] = 1.into();
                    }
                    fs::write(&log, format!("{r}\n")).unwrap();
                }
            }
            let original = (fs::read(&pcm).unwrap(), fs::read(&log).ok());
            assert!(complete(dir, &plan).is_err(), "{damage}");
            assert!(Journal::resume(dir, &plan).is_err(), "{damage}");
            assert_eq!(
                (fs::read(&pcm).unwrap(), fs::read(&log).ok()),
                original,
                "{damage}"
            );
        }
    }
}
