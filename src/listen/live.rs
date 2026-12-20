//! Follow a writer's append-only journal. Pin both files, including across
//! --discard-checkpoint. Only verified record boundaries are addressable.
use super::{bookmark, server::Audio, Book, Chapter, Pages, Playlist};
use crate::{
    checkpoint,
    timing::{self, Timed},
    Plan, SR,
};
use anyhow::{ensure, Result};
use serde::Serialize;
use std::{fs::File, path::Path};

pub(super) struct Live {
    plan: Plan,
    digest: String,
    log: File,
    cursor: checkpoint::Cursor,
    book: Book,
    passages: Vec<(u64, Vec<Timed>)>,
}

pub(super) fn open(
    dir: &Path,
    slug: &str,
    plan: Plan,
    digest: String,
    initial_speed: f64,
) -> Result<(Audio, Playlist)> {
    plan.validate()?;
    let book = Book {
        title: plan.title.clone().unwrap_or_else(|| slug.to_owned()),
        author: plan.author.clone().unwrap_or_default(),
        voice: plan.voice.clone(),
        duration: 0.,
        encoded_speed: 1.,
        initial_speed,
        chapters: vec![],
    };
    // The key must already match the eventual M4B, even at unit zero.
    let text = plan
        .units
        .iter()
        .enumerate()
        .filter(|(i, _)| !plan.is_pause(*i))
        .flat_map(|(_, unit)| unit.split_whitespace());
    let mut bookmark = bookmark::Store::new(&book, text);
    let audio = Audio::growing(&dir.join("audio.s16"))?;
    let mut live = Live {
        plan,
        digest,
        log: File::open(dir.join("timed.jsonl"))?,
        cursor: checkpoint::Cursor::default(),
        book,
        passages: vec![],
    };
    live.refresh(&mut audio.file.lock().unwrap(), &mut bookmark)?;
    Ok((
        audio,
        Playlist {
            pages: Pages::Growing(Box::new(live)),
            bookmark,
        },
    ))
}

impl Live {
    pub(super) fn refresh(&mut self, pcm: &mut File, bookmark: &mut bookmark::Store) -> Result<()> {
        let mut samples = self.cursor.samples;
        for mut record in self
            .cursor
            .poll(&self.plan, &self.digest, &mut self.log, Some(pcm))?
        {
            let offset = self.book.duration;
            if let Some((unit, title)) = self.plan.chapters.get(self.book.chapters.len()) {
                if *unit == self.passages.len() {
                    self.book.chapters.push(Chapter {
                        title: title.clone(),
                        start: offset,
                    });
                }
            }
            for word in &mut record.timed {
                word.start_s += offset;
                word.end_s += offset;
            }
            samples += record.samples as u64;
            self.book.duration = samples as f64 / SR as f64;
            bookmark.extend(&record.timed, self.book.duration);
            self.passages.push((samples, record.timed));
        }
        ensure!(
            samples <= u64::from(u32::MAX - 36) / 2,
            "checkpoint exceeds WAV size limit, use the M4B"
        );
        Ok(())
    }

    pub(super) fn bytes(&self, units: Option<usize>) -> Option<u64> {
        let index = units.unwrap_or(self.passages.len()).checked_sub(1)?;
        self.passages.get(index).map(|(samples, _)| samples * 2)
    }

    /// A line never spans a commit boundary, so a delta only appends lines.
    pub(super) fn json(&self, after: usize) -> Result<Vec<u8>> {
        #[derive(Serialize)]
        struct Update<'a> {
            #[serde(flatten)]
            book: &'a Book,
            units: usize,
            total: usize,
            lines: Vec<&'a [Timed]>,
        }
        let lines = self.passages[after..]
            .iter()
            .flat_map(|(_, words)| timing::groups(words, &[], 14))
            .collect();
        Ok(serde_json::to_vec(&Update {
            book: &self.book,
            units: self.passages.len(),
            total: self.plan.units.len(),
            lines,
        })?)
    }

    pub(super) fn units(&self) -> usize {
        self.passages.len()
    }
}
