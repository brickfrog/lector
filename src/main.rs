//! lector — render a book into a chaptered read-along audiobook (.m4b + .ass).
//!
//!   lector book.epub -o out/
//!   lector listen out/book.m4b
//!   lector voices
//!   lector --help
//!
//! Source extraction -> versioned speech plan -> journaled PCM -> chaptered outputs.

mod ass;
mod checkpoint;
mod chunk;
mod clean;
mod epub;
mod frontend;
mod listen;
mod output;
mod pdf;
mod plan;
mod rocm;
mod source;
mod synth;
mod timing;

use anyhow::{bail, Context, Result};
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand};
use frontend::{Frontend, Guide, Preparer};
use plan::Plan;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;
use synth::Device;

const SR: usize = 24000;
const WPM: f64 = 170.0; // Kokoro's rough speaking rate, for estimates only
const DEFAULT_VOICE: &str = "af_bella";
const DEFAULT_SPEED: f64 = 1.25;

#[derive(Parser)]
#[command(
    name = "lector",
    version,
    about = "Render a book into a chaptered read-along audiobook (.m4b + word-synced .ass)",
    after_help = "Play the result with:  lector listen out/book.m4b",
    subcommand_precedence_over_arg = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,

    /// Asset directory (also LECTOR_ASSETS); overrides automatic discovery
    #[arg(long, global = true, value_name = "DIR")]
    assets: Option<PathBuf>,
    #[command(flatten)]
    render: RenderArgs,
}

#[derive(Args)]
struct OutputArgs {
    /// Output directory
    #[arg(short, long, default_value = ".", value_name = "DIR")]
    out: PathBuf,

    /// Speaking speed multiplier, 0.25-4.0 (pitch-preserving; subtitles and
    /// chapters stay in sync)
    #[arg(short, long, default_value_t = DEFAULT_SPEED, value_name = "X")]
    speed: f64,

    /// AAC bitrate in kbit/s
    #[arg(short, long, default_value_t = 64, value_name = "KBPS")]
    bitrate: u32,

    /// Max words per read-along subtitle line
    #[arg(long, default_value_t = 12, value_name = "N")]
    line_words: usize,

    /// Subtitle font
    #[arg(long, default_value = "Georgia", value_name = "FONT")]
    sub_font: String,

    /// Subtitle font size (720p canvas)
    #[arg(long, default_value_t = 40, value_name = "PT")]
    sub_size: u32,

    /// Skip embedding cover art
    #[arg(long)]
    no_cover: bool,

    /// Also export word timings as JSON and conventional SRT subtitles
    #[arg(long)]
    export_timings: bool,
}

#[derive(Args)]
struct RenderArgs {
    /// Book to render (.pdf, .epub, .mobi, .azw3, .fb2, ...)
    input: Option<PathBuf>,

    /// Kokoro voice (see `lector voices`)
    #[arg(short, long, default_value = DEFAULT_VOICE, value_name = "NAME")]
    voice: String,

    /// espeak accent: "a" (en-us), "b" (en-gb), or any espeak voice id.
    /// Default: inferred from the voice prefix
    #[arg(short, long, value_name = "LANG")]
    lang: Option<String>,

    /// Pronunciation and alignment (default: Misaki for Bella in US English, eSpeak otherwise)
    #[arg(long, value_enum)]
    frontend: Option<Frontend>,

    /// PDF outline levels to use, 0 selects layout heuristics only
    #[arg(long, default_value_t = 1)]
    pdf_outline_depth: u8,

    /// Copy matching units from a completed checkpoint into a separate output directory
    #[arg(long, value_name = "CHECKPOINT")]
    reuse_from: Option<PathBuf>,

    /// Always synthesize these 1-based destination units, e.g. 2,7-9
    #[arg(long, requires = "reuse_from", value_name = "RANGES")]
    regenerate_units: Option<String>,

    /// Inference backend (ROCm requires just setup-rocm)
    #[arg(long, value_enum, default_value = "cpu")]
    device: Device,

    /// onnxruntime threads [default: all cores]
    #[arg(short = 'j', long, value_name = "N")]
    threads: Option<usize>,

    /// Keep the checkpoint dir after a successful render (now the default)
    #[arg(long)]
    keep_checkpoint: bool,

    /// Delete reusable audio/timings after successful encoding
    #[arg(long, conflicts_with = "keep_checkpoint")]
    discard_checkpoint: bool,

    /// Start the local player during rendering and keep it running after encoding
    #[arg(long, conflicts_with = "dry_run")]
    listen: bool,

    /// With --listen, print the URL without opening a browser
    #[arg(long, requires = "listen")]
    no_open: bool,

    /// Parse and plan only: print the chapter breakdown and exit
    #[arg(long)]
    dry_run: bool,

    #[command(flatten)]
    output: OutputArgs,
    /// Include chapter numbers/ranges from --dry-run (e.g. 2-5,8)
    #[arg(long)]
    chapters: Option<String>,
    /// Exclude chapter numbers/ranges (e.g. 1,9-12)
    #[arg(long)]
    exclude_chapters: Option<String>,
    /// JSON dictionary mapping written words to spoken replacements
    #[arg(long, value_name = "FILE")]
    pronunciations: Option<PathBuf>,
    #[arg(skip)]
    preview_words: Option<usize>,
}

impl RenderArgs {
    fn language(&self) -> &str {
        match self.lang.as_deref() {
            Some("a") => "en-us",
            Some("b") => "en-gb",
            Some(other) => other,
            None => infer_lang(&self.voice),
        }
    }

    fn frontend(&self) -> Frontend {
        self.frontend
            .unwrap_or_else(|| default_frontend(&self.voice, self.language()))
    }
}

impl std::ops::Deref for RenderArgs {
    type Target = OutputArgs;
    fn deref(&self) -> &OutputArgs {
        &self.output
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// List installed voices
    Voices,
    /// Play a rendered book or follow a checkpoint while it renders
    Listen(listen::Args),
    /// Check external tools, asset integrity and model compatibility
    Doctor {
        #[arg(long, value_enum, default_value = "cpu")]
        device: Device,
        #[arg(short, long, default_value = DEFAULT_VOICE)]
        voice: String,
        /// Also run inference on short and near-limit model inputs
        #[arg(long)]
        full: bool,
    },
    /// Render a short audition (about 25 seconds with default settings)
    Preview {
        #[arg(long, default_value_t = 85, value_parser = clap::value_parser!(u32).range(1..))]
        words: u32,
        #[command(flatten)]
        render: Box<RenderArgs>,
    },
    /// Export the extracted text for inspection, without loading the model
    Inspect {
        input: PathBuf,
        /// PDF outline levels to use, 0 selects layout heuristics only
        #[arg(long, default_value_t = 1)]
        pdf_outline_depth: u8,
        /// Write plain text to a file instead of stdout
        #[arg(short, long)]
        out: Option<PathBuf>,
        #[arg(long)]
        chapters: Option<String>,
        #[arg(long)]
        exclude_chapters: Option<String>,
    },
    /// List numbered passages and timing methods in a saved speech plan
    Units { checkpoint: PathBuf },
    /// Encode a completed checkpoint without source book, model or eSpeak
    Reencode {
        checkpoint: PathBuf,
        #[command(flatten)]
        output: OutputArgs,
    },
}

fn slugify(s: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

/// Kokoro voice naming: `<lang><gender>_<name>` (af_heart, bm_george, ...).
fn describe_voice(name: &str) -> String {
    let mut c = name.chars();
    let lang = match c.next() {
        Some('a') => "American English",
        Some('b') => "British English",
        Some('e') => "Spanish",
        Some('f') => "French",
        Some('h') => "Hindi",
        Some('i') => "Italian",
        Some('j') => "Japanese",
        Some('p') => "Brazilian Portuguese",
        Some('z') => "Mandarin",
        _ => return String::new(),
    };
    match c.next() {
        Some('f') => format!("{lang}, female"),
        Some('m') => format!("{lang}, male"),
        _ => String::new(),
    }
}

/// espeak voice for a Kokoro voice prefix, when --lang isn't given.
fn infer_lang(voice: &str) -> &'static str {
    match voice.chars().next() {
        Some('a') => "en-us",
        Some('e') => "es",
        Some('f') => "fr-fr",
        Some('h') => "hi",
        Some('i') => "it",
        Some('j') => "ja",
        Some('p') => "pt-br",
        Some('z') => "cmn",
        _ => "en-gb",
    }
}

fn default_frontend(voice: &str, lang: &str) -> Frontend {
    match (voice, lang) {
        (DEFAULT_VOICE, "en-us") => Frontend::Misaki,
        _ => Frontend::Espeak,
    }
}

fn installed_voices() -> Vec<String> {
    let mut v: Vec<String> = vec![];
    if let Ok(rd) = fs::read_dir(asset("")) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "bin") {
                if let Some(stem) = p.file_stem() {
                    v.push(stem.to_string_lossy().into_owned());
                }
            }
        }
    }
    v.sort();
    v
}

fn list_voices() {
    let dir = asset("");
    let v = installed_voices();
    if v.is_empty() {
        println!("no voices in {} (run: just vendor)", dir.display());
        return;
    }
    let w = v.iter().map(|n| n.len()).max().unwrap_or(0);
    println!("voices in {}:", dir.display());
    for n in &v {
        let mut desc = describe_voice(n);
        if n == DEFAULT_VOICE {
            desc.push_str(" (default)");
        }
        println!("  {n:w$}  {}", desc.trim());
    }
}

static ASSET_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

fn asset(name: &str) -> PathBuf {
    ASSET_DIR.get_or_init(|| discover_assets(None)).join(name)
}

fn discover_assets(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(path) = explicit.or_else(|| std::env::var_os("LECTOR_ASSETS").map(PathBuf::from)) {
        return path;
    }
    let mut candidates = vec![PathBuf::from("assets")];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.join("assets"));
        }
    }
    if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
        candidates.push(PathBuf::from(data).join("lector/assets"));
    } else if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join(".local/share/lector/assets"));
    }
    candidates
        .into_iter()
        .find(|p| p.is_dir())
        .unwrap_or_else(|| PathBuf::from("assets"))
}

fn f32_to_s16(f: &[f32]) -> Vec<u8> {
    let mut b = Vec::with_capacity(f.len() * 2);
    for &x in f {
        let s = x.clamp(-1.0, 1.0);
        let v = if s < 0.0 { s * 32768.0 } else { s * 32767.0 } as i16;
        b.extend_from_slice(&v.to_le_bytes());
    }
    b
}

/// "1h23m" / "17m" / "42s" — for estimates and progress, not timestamps.
fn fmt_dur(secs: f64) -> String {
    let s = secs.round() as i64;
    if s >= 3600 {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{}m", s / 60)
    } else {
        format!("{s}s")
    }
}

fn main() -> Result<()> {
    let matches = Cli::command().get_matches();
    if matches.subcommand_name().is_some() {
        for id in matches.ids() {
            if id != "assets"
                && matches.value_source(id.as_str()) == Some(clap::parser::ValueSource::CommandLine)
            {
                bail!("place render/output options after the subcommand (only --assets is global)");
            }
        }
    }
    let cli = Cli::from_arg_matches(&matches)?;
    ASSET_DIR.set(discover_assets(cli.assets)).ok();
    match cli.command {
        Some(Cmd::Voices) => {
            list_voices();
            Ok(())
        }
        Some(Cmd::Doctor {
            voice,
            full,
            device,
        }) => doctor(&voice, full, device),
        Some(Cmd::Listen(args)) => listen::run(args),
        Some(Cmd::Preview { words, mut render }) => {
            render.preview_words = Some(words as usize);
            run_render(*render)
        }
        Some(Cmd::Inspect {
            input,
            pdf_outline_depth,
            out,
            chapters,
            exclude_chapters,
        }) => {
            let input = fs::canonicalize(input)?;
            let doc = source::load(
                input.to_str().context("input path must be UTF-8")?,
                pdf_outline_depth,
            )?;
            let chapters = plan::select(
                doc.blocks,
                chapters.as_deref(),
                exclude_chapters.as_deref(),
                None,
            )?;
            let text = chapters
                .iter()
                .flat_map(|c| c.paras.iter())
                .cloned()
                .collect::<Vec<_>>()
                .join("\n\n")
                + "\n";
            if let Some(out) = out {
                fs::write(out, text)?;
            } else {
                print!("{text}");
            }
            Ok(())
        }
        Some(Cmd::Units { checkpoint }) => plan::list_units(&checkpoint),
        Some(Cmd::Reencode { checkpoint, output }) => output::reencode(&checkpoint, &output),
        None => run_render(cli.render),
    }
}

fn render_passage(
    synth: &mut synth::Synth,
    prep: &Preparer,
    text: &str,
    speech: &frontend::Speech,
) -> Result<(Vec<u8>, Vec<timing::Timed>)> {
    if matches!(speech.timing, Guide::Pause) {
        // Half a second of mono 16-bit silence.
        return Ok((vec![0; SR], vec![]));
    }
    let (wav, dur) = synth.run(prep.ids(speech)?)?;
    let words: Vec<_> = text.split_whitespace().map(String::from).collect();
    let timed = match &speech.timing {
        Guide::Spans(r) => timing::from_spans(&words, r, &dur),
        Guide::Weights(w) => timing::align_words(&words, w, &speech.phonemes, &dur),
        Guide::Pause => unreachable!(),
    };
    Ok((f32_to_s16(&wav), timed))
}

fn run_render(cli: RenderArgs) -> Result<()> {
    output::validate_output(&cli)?;
    let Some(input) = &cli.input else {
        Cli::command().print_help().ok();
        std::process::exit(2)
    };
    let input = fs::canonicalize(input)
        .with_context(|| format!("no such file: {}", input.display()))?
        .to_str()
        .context("input path must be UTF-8")?
        .to_string();

    if cli.dry_run {
        return plan::dry_run(&input, &cli);
    }

    anyhow::ensure!(cli.threads != Some(0), "thread count must be positive");
    anyhow::ensure!(
        !cli.voice.is_empty()
            && cli
                .voice
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_'),
        "voice must be an installed voice name, not a path"
    );
    let encoder = Command::new("ffmpeg")
        .arg("-version")
        .output()
        .context("ffmpeg is required; run lector doctor before rendering")?;
    anyhow::ensure!(
        encoder.status.success(),
        "ffmpeg is not working; run lector doctor"
    );
    let voice = &cli.voice;
    let espeak_lang = cli.language();
    let frontend = cli.frontend();
    let voice_bin = asset(&format!("{voice}.bin"));
    if !voice_bin.exists() {
        let have = installed_voices();
        if have.is_empty() {
            bail!("voice '{voice}' not found and no voices installed (run: just vendor)");
        }
        bail!("voice '{voice}' not found; run scripts/vendor.py or choose an installed voice with -v: {}", have.join(", "));
    }
    anyhow::ensure!(
        cli.device == Device::Cpu || cli.threads.is_none(),
        "-j applies only to the CPU backend"
    );
    let threads = cli.threads.unwrap_or_else(|| {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(8)
    });

    let fname = Path::new(&input)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "book".into());
    let mut slug = {
        let s = slugify(&fname);
        if s.is_empty() {
            "book".into()
        } else {
            s
        }
    };
    let tokenizer = asset("tokenizer.json");
    let mut prep = Preparer::new(&tokenizer, espeak_lang, frontend)?;
    let dictionary = if let Some(path) = &cli.pronunciations {
        prep.set_pronunciations(path)?;
        Some(checkpoint::digest(path)?)
    } else {
        None
    };
    let espeak = Command::new("espeak-ng")
        .arg("--version")
        .output()
        .context("run espeak-ng")?;
    anyhow::ensure!(
        espeak.status.success(),
        "cannot determine espeak-ng version"
    );
    let engine = checkpoint::hash(&serde_json::to_vec(&(
        "kokoro-v4",
        voice,
        espeak_lang,
        frontend,
        espeak.stdout,
        cli.device.model_id()?,
        checkpoint::digest(&tokenizer)?,
        checkpoint::digest(&voice_bin)?,
    ))?);
    let identity = vec![
        "lector-plan-v4".into(),
        engine.clone(),
        checkpoint::digest(Path::new(&input))?,
        serde_json::to_string(&(
            &cli.chapters,
            &cli.exclude_chapters,
            cli.preview_words,
            cli.pdf_outline_depth,
            dictionary,
            &cli.regenerate_units,
        ))?,
    ];
    if cli.preview_words.is_some() {
        let key = checkpoint::hash(&serde_json::to_vec(&identity)?);
        slug.push_str(&format!("-preview-{voice}-{}", &key[..12]));
    }
    let out_dir = &cli.out;
    fs::create_dir_all(out_dir)?;
    let render_lock = checkpoint::lock(&out_dir.join(format!(".{slug}.lock")))?;
    output::manage_timings(out_dir, &slug, cli.export_timings)?;
    let ckpt = out_dir.join(format!(".{slug}.ckpt"));
    let plan_path = ckpt.join("plan.json");
    let mut reuse = cli
        .reuse_from
        .as_deref()
        .map(|path| checkpoint::Reuse::open(path, &engine))
        .transpose()?;
    let existing = plan_path.try_exists()?;
    if !existing {
        checkpoint::require_fresh(&ckpt)?;
    }
    let backend = match cli.device {
        Device::Cpu => format!("CPU, {threads} threads"),
        Device::Rocm => "ROCm".to_string(),
    };
    println!(
        "{fname} -> {}  [voice {voice} ({espeak_lang}), {:?}, speed {}x, {backend}]",
        out_dir.join(format!("{slug}.m4b")).display(),
        frontend,
        cli.speed
    );
    let plan: Plan = if existing {
        let p: Plan = serde_json::from_slice(&fs::read(&plan_path)?)?;
        anyhow::ensure!(
            p.is_current()
                && p.identity == identity
                && p.engine == engine
                && p.voice == *voice
                && p.lang == espeak_lang
                && p.frontend == Some(frontend),
            "checkpoint {} belongs to different input/assets or an older version; use a fresh output directory",
            ckpt.display()
        );
        p
    } else {
        plan::compute(&input, &mut prep, &cli, identity, engine)?
    };
    let units = &plan.units;
    let forced = cli
        .regenerate_units
        .as_deref()
        .map(|s| plan::selection(s, units.len(), "unit"))
        .transpose()
        .context("invalid --regenerate-units")?
        .unwrap_or_default();
    let mut synth = synth::Synth::new(cli.device, &voice_bin, threads)
        .context("init Kokoro (check assets with doctor)")?;
    if !existing {
        fs::create_dir_all(&ckpt)?;
        checkpoint::sync_dir(out_dir)?;
        checkpoint::atomic_write(&plan_path, &serde_json::to_vec(&plan)?)?;
    }
    let mut journal = checkpoint::Journal::resume(&ckpt, &plan)?;
    let player = if cli.listen {
        Some(listen::during_render(&ckpt, cli.speed, !cli.no_open)?)
    } else {
        let command = if std::env::var_os("CARGO_MANIFEST_DIR").is_some() {
            "just"
        } else {
            "lector"
        };
        println!(
            "Listen while rendering in another terminal: {command} listen '{}'",
            ckpt.to_string_lossy().replace('\'', "'\\''")
        );
        None
    };
    let done = journal.next;
    if done > 0 {
        println!("resuming: {done}/{} units committed", units.len());
    }
    let t0 = Instant::now();
    let start_samples = journal.samples;
    let mut reused = 0;
    for (i, text) in units.iter().enumerate().skip(done) {
        let mut copied = false;
        if let Some(cache) = &mut reuse {
            if !forced.contains(&(i + 1)) {
                copied = cache.copy(&plan.unit_key(i)?, &mut journal)?;
            }
        }
        if copied {
            reused += 1;
        } else {
            let passage = &plan.prepared[i];
            let (pcm, timed) = render_passage(&mut synth, &prep, text, &passage.speech)
                .with_context(|| {
                    format!(
                        "chapter {}, paragraph {}, unit {}",
                        passage.chapter,
                        passage.paragraph,
                        i + 1
                    )
                })?;
            journal.append(&pcm, timed)?;
        }
        let total_samples = journal.samples;
        if i.is_multiple_of(10) || i == units.len() - 1 {
            let audio_min = total_samples as f64 / SR as f64 / 60.0;
            let run_audio = (total_samples - start_samples) as f64 / SR as f64;
            let elapsed = t0.elapsed().as_secs_f64();
            let rtf = if run_audio > 0.0 {
                elapsed / run_audio
            } else {
                0.0
            };
            let done_run = (i + 1 - done) as f64;
            let eta = elapsed / done_run * (units.len() - i - 1) as f64;
            // GPU kernel initialization dominates the first unit.
            let eta = if cli.device == Device::Rocm && done_run == 1. && i + 1 < units.len() {
                "warming up".into()
            } else {
                fmt_dur(eta)
            };
            print!(
                "\r  unit {}/{}  audio {audio_min:.0}min  RTF {rtf:.2}x  ETA {eta}   ",
                i + 1,
                units.len(),
            );
            std::io::stdout().flush().ok();
        }
    }
    drop(synth);
    drop(journal);
    println!();
    if reuse.is_some() {
        println!("reused {reused} units from source checkpoint");
    }
    drop(reuse);
    output::assemble(&plan, &ckpt, &slug, &cli, Some(&input))?;
    if cli.discard_checkpoint {
        fs::remove_dir_all(&ckpt)?;
    } else {
        println!("checkpoint kept: {}", ckpt.display());
    }
    drop(render_lock);
    if let Some(player) = player {
        println!("Rendering complete. Press Ctrl+C to stop the player.");
        player
            .join()
            .map_err(|_| anyhow::anyhow!("local player stopped unexpectedly"))?;
    }
    Ok(())
}

fn doctor(voice: &str, full: bool, device: Device) -> Result<()> {
    let mut errors = vec![];
    println!("assets: {}", asset("").display());
    for (tool, arg, required) in [
        ("espeak-ng", "--version", true),
        ("ffmpeg", "-version", true),
        ("pdftotext", "-v", false),
        ("pdftohtml", "-v", false),
        ("pdfinfo", "-v", false),
        ("pdftoppm", "-v", false),
        ("ebook-convert", "--version", false),
    ] {
        match Command::new(tool).arg(arg).output() {
            Ok(out) if out.status.success() => println!("ok: {tool}"),
            _ if required => errors.push(format!("missing or broken {tool}")),
            _ => println!("optional: {tool} unavailable (PDF/Calibre support limited)"),
        }
    }
    anyhow::ensure!(
        voice.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !voice.is_empty(),
        "invalid voice name"
    );
    let manifest: serde_json::Value = serde_json::from_str(include_str!("../scripts/assets.json"))?;
    for entry in manifest["files"]
        .as_array()
        .context("invalid asset manifest")?
    {
        let path = entry["path"].as_str().context("invalid asset path")?;
        let name = Path::new(path).file_name().unwrap().to_str().unwrap();
        if name != "tokenizer.json" && name != format!("{voice}.bin") {
            continue;
        }
        match checkpoint::digest(&asset(name)) {
            Ok(sum) if Some(sum.as_str()) == entry["sha256"].as_str() => {
                println!("ok: {name} checksum")
            }
            _ => errors.push(format!(
                "{name} missing or differs from pinned asset; run scripts/vendor.py"
            )),
        }
    }
    let prebuilt = if device == Device::Rocm {
        device.model_id()?;
        println!("ok: pinned ROCm model and config checksums");
        false
    } else {
        let model_metadata = asset("kokoro_dur.json");
        let pinned = manifest["prebuilt"]["sha256"]
            .as_str()
            .context("missing prebuilt hash")?;
        let hash = device
            .model_id()
            .context("model missing; use scripts/vendor.py --prebuilt in a fresh directory")?;
        let prebuilt = hash == pinned;
        if prebuilt {
            println!("ok: pinned prebuilt model checksum");
        } else if model_metadata.try_exists()? {
            let metadata: serde_json::Value = serde_json::from_slice(&fs::read(model_metadata)?)?;
            if metadata["sha256"].as_str() != Some(hash.as_str()) {
                errors.push("model checksum differs from export metadata".into());
            } else {
                println!("ok: model checksum");
            }
        }
        prebuilt
    };
    if errors.is_empty() {
        let mut synth = synth::Synth::new(device, &asset(&format!("{voice}.bin")), 1)?;
        let kind = match synth.graph() {
            Some(synth::Graph::Timestamped) => {
                anyhow::ensure!(prebuilt, "timestamped graph differs from pinned model");
                "Timestamped"
            }
            Some(synth::Graph::Export) => {
                if !asset("kokoro_dur.json").exists() {
                    println!("note: local export has no checksum sidecar; checking inference only");
                }
                "Export"
            }
            None => "ROCm",
        };
        let lang = infer_lang(voice);
        let mut prep = Preparer::new(
            &asset("tokenizer.json"),
            lang,
            default_frontend(voice, lang),
        )?;
        let speech = prep.prepare(&["Ready."], 1)?;
        let tokens = prep.ids(&speech)?;
        synth.run(tokens.clone())?;
        println!("ok: {kind} model inference and duration output");
        if full {
            for n in [1, 500, 510] {
                let sample = tokens.iter().copied().cycle().take(n).collect();
                synth
                    .run(sample)
                    .with_context(|| format!("inference with {n} content tokens"))?;
                println!("ok: {n} content tokens");
            }
        }
    }
    anyhow::ensure!(
        errors.is_empty(),
        "doctor found problems:\n{}",
        errors.join("\n")
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bella_is_the_default_for_render_preview_and_doctor() {
        let render = Cli::try_parse_from(["lector", "book.epub"]).unwrap().render;
        let Some(Cmd::Preview {
            render: preview, ..
        }) = Cli::try_parse_from(["lector", "preview", "book.epub"])
            .unwrap()
            .command
        else {
            panic!("expected preview")
        };
        for args in [&render, preview.as_ref()] {
            assert_eq!(args.voice, "af_bella");
            assert_eq!(args.language(), "en-us");
            assert_eq!(args.frontend(), Frontend::Misaki);
            assert_eq!(args.speed, 1.25);
        }
        assert!(matches!(
            Cli::try_parse_from(["lector", "doctor"]).unwrap().command,
            Some(Cmd::Doctor { voice, .. }) if voice == "af_bella"
        ));
    }

    #[test]
    fn speech_defaults_respect_overrides() {
        let args = Cli::try_parse_from(["lector", "book.epub", "-v", "bm_george", "-s", "1"])
            .unwrap()
            .render;
        assert_eq!(args.speed, 1.0);
        assert_eq!(args.language(), "en-gb");
        assert_eq!(args.frontend(), Frontend::Espeak);
        for options in [["--lang", "es"], ["--frontend", "espeak"]] {
            let args = Cli::try_parse_from(["lector", "book.epub"].into_iter().chain(options))
                .unwrap()
                .render;
            assert_eq!(args.frontend(), Frontend::Espeak);
        }
    }

    #[test]
    fn cli_structure_and_reencode_options() {
        Cli::command().debug_assert();
        assert!(Cli::try_parse_from(["lector", "--assets", "custom", "doctor"]).is_ok());
        assert!(Cli::try_parse_from(["lector", "preview", "book.epub", "--words", "0"]).is_err());
        assert!(
            Cli::try_parse_from(["lector", "reencode", ".book.ckpt", "--voice", "af_heart"])
                .is_err()
        );
    }
}
