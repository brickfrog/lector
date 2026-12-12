//! Store a position between word starts so that a different encoding of the
//! same book can resume at the same words, even on a different media clock.
use super::Book;
use crate::{ass, checkpoint, timing::Timed};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{env, fs, io::ErrorKind, path::PathBuf, sync::Mutex};

#[derive(Serialize, Deserialize)]
struct Bookmark {
    interval: usize,
    fraction: f64,
    speed: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Update {
    position: f64,
    speed: f64,
    revision: u64,
}

pub(super) struct Store {
    path: Option<PathBuf>,
    starts: Vec<f64>,
    encoded_speed: f64,
    last_revision: Mutex<u64>,
}

fn state_dir() -> Option<PathBuf> {
    env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            env::home_dir()
                .filter(|p| p.is_absolute())
                .map(|home| home.join(".local/state"))
        })
        .map(|dir| dir.join("lector/bookmarks"))
}

impl Store {
    pub(super) fn new(book: &Book, words: &[Timed]) -> Self {
        let mut key = Sha256::new();
        let mut field = |text: &str| {
            key.update((text.len() as u64).to_le_bytes());
            key.update(text.as_bytes());
        };
        field(&book.title);
        field(&book.author);
        let mut starts = Vec::with_capacity(words.len() + 2);
        starts.push(0.);
        for word in words {
            // Match the text a listener gets from an ASS-only export.
            field(ass::escape(&word.text).trim());
            starts.push(word.start_s.min(book.duration));
        }
        starts.push(book.duration);
        Self {
            path: state_dir().map(|dir| dir.join(format!("{:x}.json", key.finalize()))),
            starts,
            encoded_speed: book.encoded_speed,
            last_revision: Mutex::new(0),
        }
    }

    pub(super) fn read(&self) -> Result<Vec<u8>> {
        let path = self.path.as_ref().context("no bookmark directory")?;
        let bytes = match fs::read(path) {
            Ok(data) => data,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(b"null".to_vec()),
            Err(e) => return Err(e.into()),
        };
        let saved: Bookmark = serde_json::from_slice(&bytes)?;
        ensure!(
            saved.interval < self.starts.len() - 1
                && (0.0..=1.).contains(&saved.fraction)
                && (0.25..=4.).contains(&saved.speed),
            "invalid saved bookmark"
        );
        let start = self.starts[saved.interval];
        let end = self.starts[saved.interval + 1];
        let position = start + (end - start) * saved.fraction;
        let speed = saved
            .speed
            .clamp(self.encoded_speed * 0.25, self.encoded_speed * 4.);
        Ok(serde_json::to_vec(
            &serde_json::json!({ "position": position, "speed": speed }),
        )?)
    }

    pub(super) fn parse(&self, bytes: &[u8]) -> Option<Update> {
        let update: Update = serde_json::from_slice(bytes).ok()?;
        let duration = *self.starts.last()?;
        ((0.0..duration).contains(&update.position)
            && (0.25..=4.).contains(&update.speed)
            && (0.25..=4.).contains(&(update.speed / self.encoded_speed)))
        .then_some(update)
    }

    pub(super) fn save(&self, update: Update) -> Result<()> {
        // An earlier periodic update can arrive after the tab's final save.
        let mut latest = self.last_revision.lock().unwrap();
        if update.revision < *latest {
            return Ok(());
        }
        // Keep a reset at zero even if a later render adds leading silence.
        let (interval, fraction) = if update.position == 0. {
            (0, 0.)
        } else {
            let i = self.starts.partition_point(|&s| s <= update.position) - 1;
            (
                i,
                (update.position - self.starts[i]) / (self.starts[i + 1] - self.starts[i]),
            )
        };
        let saved = Bookmark {
            interval,
            fraction,
            speed: update.speed,
        };
        let path = self.path.as_ref().context("no bookmark directory")?;
        fs::create_dir_all(path.parent().unwrap())?;
        checkpoint::atomic_write(path, &serde_json::to_vec(&saved)?)?;
        *latest = update.revision;
        Ok(())
    }
}
