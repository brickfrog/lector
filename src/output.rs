//! Publish a complete read-only snapshot. Speed affects only this stage.
use crate::{ass, checkpoint, fmt_dur, plan::Plan, source, timing, OutputArgs, SR};
use anyhow::{Context, Result};
use std::{fs, io::Write, path::Path, process::Command};

/// Decompose a speed into ffmpeg atempo stages (each stage must be in 0.5-2.0).
fn atempo_chain(speed: f64) -> String {
    let mut parts: Vec<String> = vec![];
    let mut s = speed;
    while s > 2.0 {
        parts.push("atempo=2.0".into());
        s /= 2.0;
    }
    while s < 0.5 {
        parts.push("atempo=0.5".into());
        s *= 2.0;
    }
    parts.push(format!("atempo={s}"));
    parts.join(",")
}

// ffmetadata escaping: =, ;, #, \ and newline get a leading backslash
fn ffmeta_esc(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if matches!(c, '=' | ';' | '#' | '\\' | '\n') {
            out.push('\\');
        }
        out.push(if matches!(c, '\n' | '\r') { ' ' } else { c });
    }
    out
}

pub fn validate_output(cli: &OutputArgs) -> Result<()> {
    anyhow::ensure!(
        (0.25..=4.0).contains(&cli.speed),
        "--speed must be within 0.25-4.0"
    );
    anyhow::ensure!(
        cli.line_words > 0 && cli.sub_size > 0 && cli.bitrate > 0,
        "line words, font size and bitrate must be positive"
    );
    anyhow::ensure!(
        !cli.sub_font.contains([',', '\n', '\r']),
        "subtitle font cannot contain commas or newlines"
    );
    Ok(())
}

pub fn reencode(ckpt: &Path, cli: &OutputArgs) -> Result<()> {
    validate_output(cli)?;
    let ckpt = fs::canonicalize(ckpt)?;
    let (parent, slug) = checkpoint::location(&ckpt)?;
    let _source_lock = checkpoint::lock(&parent.join(format!(".{slug}.lock")))?;
    fs::create_dir_all(&cli.out)?;
    let _dest_lock = if fs::canonicalize(&cli.out)? != parent {
        Some(checkpoint::lock(&cli.out.join(format!(".{slug}.lock")))?)
    } else {
        None
    };
    let plan: Plan = serde_json::from_slice(&fs::read(ckpt.join("plan.json"))?)?;
    assemble(&plan, &ckpt, slug, cli, None)
}

/// Times are always expressed in seconds on the audio stream they accompany.
pub struct Timeline {
    pub starts: Vec<f64>,
    pub words: Vec<timing::Timed>,
    pub breaks: Vec<usize>,
    pub duration: f64,
}

pub fn timeline(plan: &Plan, records: Vec<checkpoint::Rec>, speed: f64) -> Timeline {
    let mut starts = Vec::with_capacity(plan.chapters.len());
    let mut merged = Vec::new();
    let mut breaks = Vec::new();
    let mut samples = 0u64;
    let seconds = |n: u64| n as f64 / SR as f64;
    let mut chapters = plan.chapters.iter().peekable();
    for (i, rec) in records.into_iter().enumerate() {
        let offset = seconds(samples);
        let chapter = chapters.next_if(|(start, _)| *start == i).is_some();
        if chapter {
            starts.push(offset / speed);
        }
        if chapter || rec.timed.is_empty() {
            breaks.push(merged.len());
        }
        for mut t in rec.timed {
            t.start_s = (t.start_s + offset) / speed;
            t.end_s = (t.end_s + offset) / speed;
            merged.push(t);
        }
        samples += rec.samples as u64;
    }
    Timeline {
        starts,
        words: merged,
        breaks,
        duration: seconds(samples) / speed,
    }
}

pub fn assemble(
    plan: &Plan,
    ckpt: &Path,
    slug: &str,
    cli: &OutputArgs,
    input: Option<&str>,
) -> Result<()> {
    let records = checkpoint::complete(ckpt, plan)?;
    let export = manage_timings(&cli.out, slug, cli.export_timings)?;
    let pcm_path = ckpt.join("audio.s16");
    let out_dir = &cli.out;
    let Timeline {
        starts,
        words: merged,
        breaks,
        duration: out_total,
    } = timeline(plan, records, cli.speed);
    let mut metadata = tempfile::NamedTempFile::new()?;
    metadata.write_all(build_ffmeta(plan, &starts, out_total, cli.speed).as_bytes())?;
    let cover = if cli.no_cover {
        None
    } else {
        input
            .and_then(|input| source::write_cover(input, ckpt))
            .or_else(|| {
                ["cover.png", "cover.jpg"]
                    .into_iter()
                    .map(|name| ckpt.join(name))
                    .find(|p| p.exists())
            })
    };

    // encode raw PCM + metadata (+ cover) -> m4b (ipod muxer: AAC + chapters + nav)
    let m4b_path = out_dir.join(format!("{slug}.m4b"));
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-y", "-f", "s16le", "-ar", "24000", "-ac", "1", "-i"])
        .arg(&pcm_path)
        .args(["-f", "ffmetadata", "-i"])
        .arg(metadata.path());
    if let Some(c) = &cover {
        cmd.arg("-i").arg(c);
    }
    cmd.args(["-map", "0:a"]);
    if cover.is_some() {
        cmd.args(["-map", "2:v"]);
    }
    if cli.speed != 1.0 {
        cmd.args(["-af", &atempo_chain(cli.speed)]);
    }
    cmd.args(["-map_metadata", "1", "-c:a", "aac", "-b:a"])
        .arg(format!("{}k", cli.bitrate));
    if cover.is_some() {
        // cover as attached picture (album art), shown by mpv / audiobook players
        cmd.args(["-c:v", "mjpeg", "-disposition:v", "attached_pic"]);
    }
    // Stage output in the destination filesystem; ffmpeg never touches a prior render.
    let staged_audio = tempfile::NamedTempFile::new_in(out_dir)?;
    let ff = cmd
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "ipod",
        ])
        .arg(staged_audio.path())
        .output()
        .context("run ffmpeg; audio/timings were preserved in the checkpoint")?;
    anyhow::ensure!(
        ff.status.success(),
        "ffmpeg failed; checkpoint preserved at {}: {}",
        ckpt.display(),
        String::from_utf8_lossy(&ff.stderr).trim()
    );
    staged_audio.as_file().sync_all()?;
    let groups = timing::groups(&merged, &breaks, cli.line_words);
    if let Some(previous) = export {
        let json = serde_json::to_vec_pretty(&merged)?;
        let srt = timing::to_srt(&groups);
        let hashes = [checkpoint::hash(&json), checkpoint::hash(srt.as_bytes())];
        let receipt = out_dir.join(format!(".{slug}.timings"));
        // An interrupted publication may leave either generation on disk.
        // Recheck after the encode in case the user edited an output meanwhile.
        anyhow::ensure!(
            manage_timings(out_dir, slug, true)? == Some(previous.clone()),
            "timing files changed while encoding"
        );
        let pending = [previous, hashes.clone().map(Some)];
        checkpoint::atomic_write(&receipt, &serde_json::to_vec(&pending)?)?;
        checkpoint::atomic_write(&out_dir.join(format!("{slug}.json")), &json)?;
        checkpoint::atomic_write(&out_dir.join(format!("{slug}.srt")), srt.as_bytes())?;
        checkpoint::atomic_write(&receipt, &serde_json::to_vec(&[hashes])?)?;
    }
    let ass_path = out_dir.join(format!("{slug}.ass"));
    let subtitles = ass::to_ass(&groups, &cli.sub_font, cli.sub_size);
    // Each artifact is atomically replaced. Checkpoint survives any publication error.
    checkpoint::atomic_write(&ass_path, subtitles.as_bytes())?;
    staged_audio.persist(&m4b_path).map_err(|e| e.error)?;
    checkpoint::sync_dir(out_dir)?;
    let audio_out = m4b_path;

    println!(
        "done: {} + {} ({}, {} words, {} chapters)",
        audio_out.display(),
        ass_path.display(),
        fmt_dur(out_total),
        merged.len(),
        plan.chapters.len()
    );
    println!("listen: lector listen {}", audio_out.display());
    println!(
        "play: mpv --sub-file={} {}",
        ass_path.display(),
        audio_out.display()
    );
    Ok(())
}

/// FFMETADATA1 doc with global title/artist + one [CHAPTER] per heading.
fn build_ffmeta(plan: &Plan, starts: &[f64], total: f64, speed: f64) -> String {
    let mut m = String::from(";FFMETADATA1\n");
    // Playback rates in the browser are relative to this already-encoded speed.
    m.push_str(&format!(
        "comment=Lector/1 {speed} {}\n",
        ffmeta_esc(&plan.voice)
    ));
    if let Some(t) = &plan.title {
        m.push_str(&format!("title={}\n", ffmeta_esc(t)));
    }
    if let Some(a) = &plan.author {
        m.push_str(&format!("artist={}\n", ffmeta_esc(a)));
    }
    let ms = |s: f64| (s * 1000.0) as i64;
    for (i, (_, ctitle)) in plan.chapters.iter().enumerate() {
        let start = ms(starts[i]);
        let end = ms(starts.get(i + 1).copied().unwrap_or(total));
        if end <= start {
            continue; // skip empty chapters (mp4 rejects zero/negative spans)
        }
        m.push_str("[CHAPTER]\nTIMEBASE=1/1000\n");
        m.push_str(&format!(
            "START={start}\nEND={end}\ntitle={}\n",
            ffmeta_esc(ctitle)
        ));
    }
    m
}

// A hash receipt stays with the output, even after discarding the checkpoint.
// Never infer ownership from the name or extension alone.
type Sidecars = [Option<String>; 2];

pub fn manage_timings(dir: &Path, slug: &str, requested: bool) -> Result<Option<Sidecars>> {
    let receipt = dir.join(format!(".{slug}.timings"));
    let hashes: Vec<Sidecars> = if receipt.try_exists()? {
        serde_json::from_slice(&fs::read(receipt)?)
            .context("invalid timing receipt; choose a fresh output directory")?
    } else {
        vec![]
    };
    let mut previous = [None, None];
    for (i, ext) in ["json", "srt"].iter().enumerate() {
        let file = dir.join(format!("{slug}.{ext}"));
        if file.try_exists()? {
            let actual = checkpoint::digest(&file)?;
            anyhow::ensure!(
                hashes.iter().any(|h| h[i].as_ref() == Some(&actual)),
                "{} is unmanaged or modified; move it aside or choose a fresh output directory",
                file.display()
            );
            previous[i] = Some(actual);
        }
    }
    Ok((requested || !hashes.is_empty()).then_some(previous))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recover_sidecars_from_interrupted_publication() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(dir.join("book.json"), b"new").unwrap();
        fs::write(dir.join("book.srt"), b"old").unwrap();
        assert!(manage_timings(dir, "book", true).is_err());
        let generations =
            [b"old", b"new"].map(|data| [checkpoint::hash(data), checkpoint::hash(data)]);
        fs::write(
            dir.join(".book.timings"),
            serde_json::to_vec(&generations).unwrap(),
        )
        .unwrap();
        assert!(manage_timings(dir, "book", false).unwrap().is_some());
        fs::write(dir.join("book.srt"), b"edited").unwrap();
        assert!(manage_timings(dir, "book", false).is_err());
    }
    #[test]
    fn tempo_stages_cover_extremes() {
        assert_eq!(atempo_chain(0.25), "atempo=0.5,atempo=0.5");
        assert_eq!(atempo_chain(4.0), "atempo=2.0,atempo=2");
    }
}
