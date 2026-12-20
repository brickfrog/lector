//! Read-along playback and local bookmarks for a single selected book.
mod bookmark;
mod live;
mod server;

use crate::{
    ass, checkpoint, output,
    timing::{self, Timed},
    Plan, DEFAULT_SPEED,
};
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use server::Audio;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

#[derive(clap::Args)]
pub struct Args {
    /// Rendered M4B, MP3, M4A, WAV, or in-progress/completed .<book>.ckpt directory
    input: PathBuf,
    /// Word JSON or Lector ASS file (default: matching .json, then .ass)
    #[arg(long, value_name = "FILE")]
    timings: Option<PathBuf>,
    /// Speed already applied to an older audio file (default: embedded speed or 1)
    #[arg(long, value_name = "X")]
    encoded_speed: Option<f64>,
    /// Local port (default: automatically assigned)
    #[arg(long, default_value_t = 0, hide_default_value = true)]
    port: u16,
    /// Print the URL without opening the browser
    #[arg(long)]
    no_open: bool,
}

#[derive(Serialize)]
struct Chapter {
    title: String,
    start: f64,
}

#[derive(Serialize)]
struct Book {
    title: String,
    author: String,
    voice: String,
    duration: f64,
    encoded_speed: f64,
    initial_speed: f64,
    chapters: Vec<Chapter>,
}

enum Pages {
    Fixed(Arc<[u8]>),
    Growing(Box<live::Live>),
}

struct Playlist {
    pages: Pages,
    bookmark: bookmark::Store,
}

impl Book {
    fn playlist(mut self, words: &[Timed], mut breaks: Vec<usize>) -> Result<Playlist> {
        ensure!(
            self.duration.is_finite() && self.duration > 0.,
            "invalid audio duration"
        );
        ensure!(
            (0.25..=4.).contains(&self.encoded_speed),
            "encoded speed must be within 0.25–4"
        );
        ensure!(!words.is_empty(), "no word timings found");
        let mut end = 0.;
        for (i, w) in words.iter().enumerate() {
            ensure!(
                !w.text.trim().is_empty()
                    && w.start_s >= end
                    && w.end_s >= w.start_s
                    && w.end_s <= self.duration + 0.15,
                "word {} has invalid timing for this recording",
                i + 1
            );
            end = w.end_s;
        }
        if self.chapters.first().is_none_or(|ch| ch.start > 0.) {
            self.chapters.insert(
                0,
                Chapter {
                    title: self.title.clone(),
                    start: 0.,
                },
            );
        }
        let mut previous = -1.;
        for c in &self.chapters {
            ensure!(
                c.start > previous && c.start >= 0. && c.start < self.duration,
                "invalid chapter start for {}",
                c.title
            );
            previous = c.start;
            breaks.push(words.partition_point(|w| w.start_s < c.start));
        }
        breaks.sort_unstable();
        #[derive(Serialize)]
        struct DisplayBook<'a> {
            #[serde(flatten)]
            book: &'a Book,
            lines: Vec<&'a [Timed]>,
        }
        let json = serde_json::to_vec(&DisplayBook {
            book: &self,
            lines: timing::groups(words, &breaks, 14),
        })?;
        let mut bookmark = bookmark::Store::new(&self, words.iter().map(|w| w.text.as_str()));
        bookmark.extend(words, self.duration);
        Ok(Playlist {
            pages: Pages::Fixed(json.into()),
            bookmark,
        })
    }
}

fn checkpoint_book(dir: &Path, initial_speed: f64) -> Result<(Audio, Playlist)> {
    let (parent, slug) = checkpoint::location(dir)?;
    let bytes = fs::read(dir.join("plan.json"))?;
    let plan: Plan = serde_json::from_slice(&bytes)?;
    if plan.is_current() {
        return live::open(dir, slug, plan, checkpoint::hash(&bytes), initial_speed);
    }
    // Legacy journals have no per-record binding to their plan or PCM.
    let _lock = checkpoint::lock(&parent.join(format!(".{slug}.lock")))?;
    let records = checkpoint::complete(dir, &plan)?;
    let timeline = output::timeline(&plan, records, 1.);
    let book = Book {
        title: plan.title.unwrap_or_else(|| slug.to_owned()),
        author: plan.author.unwrap_or_default(),
        voice: plan.voice,
        duration: timeline.duration,
        encoded_speed: 1.,
        initial_speed,
        chapters: plan
            .chapters
            .into_iter()
            .zip(timeline.starts)
            .map(|((_, title), start)| Chapter { title, start })
            .collect(),
    };
    let audio = Audio::open(&dir.join("audio.s16"), "audio/wav", true)?;
    Ok((audio, book.playlist(&timeline.words, timeline.breaks)?))
}

fn read_timings(path: &Path) -> Result<Vec<Timed>> {
    let bytes = fs::read(path)?;
    match extension(path).as_str() {
        "json" => Ok(serde_json::from_slice(&bytes)?),
        "ass" => ass::read_words(std::str::from_utf8(&bytes)?),
        _ => bail!("expected word JSON or Lector ASS"),
    }
}

fn extension(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase()
}

fn recording(path: &Path, args: &Args) -> Result<(Audio, Playlist)> {
    let mime = match extension(path).as_str() {
        "m4b" | "m4a" => "audio/mp4",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        _ => bail!(
            "expected an audiobook or in-progress/completed .<book>.ckpt directory. Render a source book first"
        ),
    };
    let audio = Audio::open(path, mime, false)?;
    let timings = if let Some(file) = &args.timings {
        file.clone()
    } else if path.with_extension("json").try_exists()? {
        path.with_extension("json")
    } else {
        let ass = path.with_extension("ass");
        ensure!(ass.try_exists()?, "no matching .json or .ass beside this book. Use --timings FILE or listen to the completed checkpoint");
        ass
    };
    let words = read_timings(&timings)
        .with_context(|| format!("read timings from {}", timings.display()))?;
    let probe = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries"])
        .arg("format=duration:format_tags=title,artist,comment:chapter=start_time:chapter_tags=title")
        .args(["-of", "json"])
        .arg(path)
        .output()
        .context("run ffprobe (part of FFmpeg)")?;
    ensure!(
        probe.status.success(),
        "ffprobe failed: {}",
        String::from_utf8_lossy(&probe.stderr).trim()
    );
    let data: serde_json::Value = serde_json::from_slice(&probe.stdout)?;
    let tags = &data["format"]["tags"];
    let metadata = tags["comment"]
        .as_str()
        .and_then(|s| s.strip_prefix("Lector/1 "));
    let metadata = metadata.unwrap_or("1");
    let (speed, voice) = metadata.split_once(' ').unwrap_or((metadata, ""));
    let speed = args.encoded_speed.map_or_else(|| speed.parse(), Ok)?;
    let mut chapters = vec![];
    if let Some(items) = data["chapters"].as_array() {
        for (i, c) in items.iter().enumerate() {
            chapters.push(Chapter {
                title: c["tags"]["title"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("Chapter {}", i + 1)),
                start: c["start_time"]
                    .as_str()
                    .context("missing chapter time")?
                    .parse()?,
            });
        }
    }
    let book = Book {
        title: tags["title"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| {
                path.file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            }),
        author: tags["artist"].as_str().unwrap_or_default().to_owned(),
        voice: voice.to_owned(),
        duration: data["format"]["duration"]
            .as_str()
            .context("missing audio duration")?
            .parse()?,
        encoded_speed: speed,
        initial_speed: speed,
        chapters,
    };
    Ok((audio, book.playlist(&words, vec![])?))
}

pub fn during_render(dir: &Path, speed: f64, launch: bool) -> Result<std::thread::JoinHandle<()>> {
    let (audio, playlist) = checkpoint_book(dir, speed)?;
    let player = server::start(audio, playlist, 0, launch)?;
    eprintln!("Listening locally. Ctrl+C stops playback and interrupts rendering.");
    Ok(player)
}

pub fn run(args: Args) -> Result<()> {
    let path =
        fs::canonicalize(&args.input).with_context(|| format!("open {}", args.input.display()))?;
    let (audio, playlist) = if path.is_dir() {
        ensure!(
            args.timings.is_none() && args.encoded_speed.is_none(),
            "a checkpoint already has its own word timings and original speed"
        );
        checkpoint_book(&path, DEFAULT_SPEED)?
    } else {
        recording(&path, &args)?
    };
    let player = server::start(audio, playlist, args.port, !args.no_open)?;
    eprintln!("Listening locally. Press Ctrl+C to stop.");
    player
        .join()
        .map_err(|_| anyhow::anyhow!("local player stopped unexpectedly"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book() -> Book {
        Book {
            title: "Fixture".into(),
            author: String::new(),
            voice: "af_bella".into(),
            duration: 2.,
            encoded_speed: 1.25,
            initial_speed: 1.25,
            chapters: vec![Chapter {
                title: "Second".into(),
                start: 1.,
            }],
        }
    }

    #[test]
    fn lines_follow_chapters_even_without_a_pause() {
        let words = [0., 1.].map(|start_s| Timed {
            text: "Word".into(),
            start_s,
            end_s: start_s + 1.,
        });
        let playlist = book().playlist(&words, vec![]).unwrap();
        let Pages::Fixed(json) = playlist.pages else {
            panic!()
        };
        let data: serde_json::Value = serde_json::from_slice(&json).unwrap();
        assert_eq!(data["chapters"][0]["start"], 0.);
        assert_eq!(data["lines"][0][0]["text"], "Word");
        assert_eq!(data["lines"][1][0]["start_s"], 1.);
    }

    #[test]
    fn reject_invalid_timings_before_starting_a_listener() {
        assert!(book().playlist(&[], vec![]).is_err());
        for (start_s, end_s) in [(-1., 1.), (1., 0.), (1., 3.), (f64::NAN, 1.)] {
            let word = Timed {
                text: "Word".into(),
                start_s,
                end_s,
            };
            assert!(book().playlist(&[word], vec![]).is_err());
        }
    }
}
