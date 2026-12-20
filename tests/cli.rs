use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

fn cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lector"))
        .args(args)
        .output()
        .unwrap()
}
fn success(out: Output) -> String {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}
fn epub(path: &Path) {
    let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let entries = [
        ("mimetype", "application/epub+zip"),
        (
            "META-INF/container.xml",
            r#"<container xmlns="urn:oasis:names:tc:opendocument:xmlns:container" version="1.0"><rootfiles><rootfile full-path="OPS/book.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
        ),
        (
            "OPS/book.opf",
            r#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="id"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="id">test</dc:identifier><dc:title>Fixture</dc:title><dc:language>en</dc:language></metadata><manifest><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/><item id="body" href="body.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="nav"/><itemref idref="body"/></spine></package>"#,
        ),
        (
            "OPS/nav.xhtml",
            r#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol><li><a href="body.xhtml#one">First chapter</a></li><li><a href="body.xhtml#two">Second chapter</a></li></ol></nav></body></html>"#,
        ),
        (
            "OPS/body.xhtml",
            r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><section id="one"><p>First prose with un<em>break</em>able words.</p><ul><li>List item.</li></ul></section><section id="two"><p>Second prose.</p><div>Container text.</div></section></body></html>"#,
        ),
    ];
    for (name, text) in entries {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}
fn checkpoint(parent: &Path) -> std::path::PathBuf {
    let dir = parent.join(".fixture.ckpt");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("plan.json"), r#"{"identity":["test"],"units":["Hello"],"chapters":[[0,"Start"]],"title":"Fixture","author":null,"voice":"test","lang":"en"}"#).unwrap();
    fs::write(dir.join("audio.s16"), vec![0u8; 48000]).unwrap();
    fs::write(
        dir.join("timed.jsonl"),
        "{\"samples\":24000,\"timed\":[{\"text\":\"Hello\",\"start_s\":0.0,\"end_s\":1.0}]}\n",
    )
    .unwrap();
    dir
}

struct Listener {
    child: Child,
    host: String,
    prefix: String,
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Listener {
    fn start(input: &Path) -> Self {
        let mut server = Self {
            child: Command::new(env!("CARGO_BIN_EXE_lector"))
                .args(["listen", "--no-open"])
                .arg(input)
                .env("XDG_STATE_HOME", input.parent().unwrap().join("state"))
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
            host: String::new(),
            prefix: String::new(),
        };
        let mut url = String::new();
        BufReader::new(server.child.stdout.take().unwrap())
            .read_line(&mut url)
            .unwrap();
        let (host, token) = url
            .trim()
            .strip_prefix("http://")
            .unwrap()
            .split_once('/')
            .unwrap();
        assert!(host.starts_with("127.0.0.1:"));
        assert_eq!(token.len(), 33);
        server.host = host.into();
        server.prefix = format!("/{token}");
        server
    }

    fn request(&self, method: &str, path: &str, extra: &str) -> (String, Vec<u8>) {
        self.send(method, path, extra, "")
    }

    fn send(&self, method: &str, path: &str, extra: &str, body: &str) -> (String, Vec<u8>) {
        let mut socket = TcpStream::connect(&self.host).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            socket,
            "{method} {}{path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nContent-Length: {}\r\n{extra}\r\n{body}",
            self.prefix, self.host, body.len()
        )
        .unwrap();
        let mut response = vec![];
        socket.read_to_end(&mut response).unwrap();
        let split = response
            .windows(4)
            .position(|chunk| chunk == b"\r\n\r\n")
            .unwrap();
        (
            String::from_utf8(response[..split].to_vec()).unwrap(),
            response[split + 4..].to_vec(),
        )
    }

    fn book(&self) -> serde_json::Value {
        self.json("book.json")
    }

    fn json(&self, name: &str) -> serde_json::Value {
        let (head, body) = self.request("GET", name, "");
        assert!(head.starts_with("HTTP/1.1 200"));
        serde_json::from_slice(&body).unwrap()
    }

    fn bookmark(&self, body: &str, status: u16) {
        let headers = format!(
            "Content-Type: application/json\r\nOrigin: http://{}\r\n",
            self.host
        );
        let (head, _) = self.send("PUT", "bookmark", &headers, body);
        assert!(head.starts_with(&format!("HTTP/1.1 {status}")), "{head}");
    }
}

#[test]
fn bookmarks_survive_restart_and_distinguish_books_with_the_same_title() {
    let d = tempfile::tempdir().unwrap();
    let cp = checkpoint(d.path());
    let server = Listener::start(&cp);
    assert!(server.json("bookmark").is_null());
    server.bookmark(r#"{"position":0.375,"speed":1.5,"revision":2}"#, 204);
    server.bookmark(r#"{"position":0.1,"speed":1.25,"revision":1}"#, 204);
    let expected = serde_json::json!({"position":0.375,"speed":1.5});
    assert_eq!(server.json("bookmark"), expected);
    drop(server);

    let other = d.path().join(".other.ckpt");
    fs::create_dir(&other).unwrap();
    for name in ["plan.json", "timed.jsonl"] {
        let text = fs::read_to_string(cp.join(name)).unwrap();
        fs::write(other.join(name), text.replace("Hello", "World")).unwrap();
    }
    fs::copy(cp.join("audio.s16"), other.join("audio.s16")).unwrap();
    assert!(Listener::start(&other).json("bookmark").is_null());
    let server = Listener::start(&cp);
    assert_eq!(server.json("bookmark"), expected);
    server.bookmark(r#"{"position":0,"speed":1.5,"revision":3}"#, 204);
    drop(server);
    assert_eq!(
        Listener::start(&cp).json("bookmark"),
        serde_json::json!({"position":0.,"speed":1.5})
    );
}

#[test]
fn bookmarks_follow_word_timing_across_renders_and_reset_to_zero() {
    let d = tempfile::tempdir().unwrap();
    let cp = checkpoint(d.path());
    let log = cp.join("timed.jsonl");
    let original = fs::read_to_string(&log).unwrap();
    let delayed = original.replace("\"start_s\":0.0", "\"start_s\":0.25");
    Listener::start(&cp).bookmark(r#"{"position":0.5,"speed":1.5,"revision":1}"#, 204);
    fs::write(&log, &delayed).unwrap();
    // Halfway through the word, even with a new quarter-second of silence.
    assert_eq!(Listener::start(&cp).json("bookmark")["position"], 0.625);
    fs::write(&log, original).unwrap();
    Listener::start(&cp).bookmark(r#"{"position":0,"speed":1.5,"revision":2}"#, 204);
    fs::write(&log, delayed).unwrap();
    assert_eq!(Listener::start(&cp).json("bookmark")["position"], 0.);
}

#[test]
fn invalid_bookmark_writes_are_rejected_and_broken_state_is_recoverable() {
    let d = tempfile::tempdir().unwrap();
    let cp = checkpoint(d.path());
    let mut server = Listener::start(&cp);
    for invalid in [
        "invalid",
        r#"{"position":1.1,"speed":1,"revision":1}"#,
        r#"{"position":0,"speed":10,"revision":1}"#,
    ] {
        server.bookmark(invalid, 400);
    }
    server.bookmark(&"x".repeat(257), 413);
    let body = r#"{"position":0.25,"speed":1.25,"revision":1}"#;
    let (head, _) = server.send("PUT", "bookmark", "Origin: https://example.org\r\n", body);
    assert!(head.starts_with("HTTP/1.1 403"));
    assert!(server.json("bookmark").is_null());
    server.bookmark(body, 204);
    let file = fs::read_dir(d.path().join("state/lector/bookmarks"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(file, b"{").unwrap();
    assert!(server
        .request("GET", "bookmark", "")
        .0
        .starts_with("HTTP/1.1 500"));
    assert_eq!(server.book()["title"], "Fixture");
    server.bookmark(body, 204);
    assert_eq!(server.json("bookmark")["position"], 0.25);
    server.prefix = "/".into();
    server.bookmark(body, 405);
}

#[test]
fn listen_streams_checkpoint_as_seekable_wav() {
    let d = tempfile::tempdir().unwrap();
    let cp = checkpoint(d.path());
    let mut server = Listener::start(&cp);
    let book = server.book();
    assert_eq!(book["title"], "Fixture");
    assert_eq!(book["initial_speed"], 1.25);
    assert_eq!(book["encoded_speed"], 1.0);
    assert_eq!(book["chapters"][0]["title"], "Start");
    assert_eq!(book["lines"][0][0]["text"], "Hello");
    let (head, empty) = server.request("HEAD", "audio", "");
    assert!(
        head.contains("Content-Length: 48044") && empty.is_empty(),
        "{head}"
    );
    let (head, data) = server.request("GET", "audio", "Range: bytes=0-47\r\n");
    assert!(head.starts_with("HTTP/1.1 206"));
    assert!(head.contains("Content-Range: bytes 0-47/48044"));
    assert_eq!(data.len(), 48);
    assert_eq!(&data[..4], b"RIFF");
    assert_eq!(&data[8..12], b"WAVE");
    assert_eq!(&data[40..44], &48000u32.to_le_bytes());
    assert_eq!(&data[44..], &[0; 4]);
    let (_, tail) = server.request("GET", "audio", "Range: bytes=-7\r\n");
    assert_eq!(tail, [0; 7]);
    let (head, _) = server.request("GET", "audio", "Range: bytes=48044-\r\n");
    assert!(head.starts_with("HTTP/1.1 416"));
    assert!(server
        .request("POST", "audio", "")
        .0
        .starts_with("HTTP/1.1 405"));
    assert!(server
        .request("GET", "plan.json", "")
        .0
        .starts_with("HTTP/1.1 404"));
    server.prefix = "/".into();
    assert!(server
        .request("GET", "audio", "")
        .0
        .starts_with("HTTP/1.1 404"));
}

#[test]
fn listen_reports_missing_or_broken_timings() {
    let d = tempfile::tempdir().unwrap();
    let audio = d.path().join("book.m4b");
    fs::write(&audio, b"dummy").unwrap();
    let run = || cli(&["listen", "--no-open", audio.to_str().unwrap()]);
    assert!(String::from_utf8_lossy(&run().stderr).contains("--timings"));
    fs::write(audio.with_extension("ass"), "Dialogue: broken").unwrap();
    assert!(String::from_utf8_lossy(&run().stderr).contains("missing ASS start"));
    fs::write(audio.with_extension("json"), "bad JSON").unwrap();
    assert!(String::from_utf8_lossy(&run().stderr).contains("book.json"));
}

#[test]
fn epub_navigation_selection_and_text_export() {
    let d = tempfile::tempdir().unwrap();
    let book = d.path().join("book.epub");
    epub(&book);
    let book = book.to_str().unwrap();
    let text = success(cli(&["inspect", book]));
    assert!(
        text.contains("unbreakable")
            && text.contains("List item.")
            && text.contains("Container text.")
    );
    assert!(!text.contains("First chapter")); // nav labels aren't narrated
    let plan = success(cli(&[book, "--dry-run"]));
    assert!(
        plan.contains("First chapter")
            && plan.contains("Second chapter")
            && plan.contains("2 chapters")
    );
    let text = success(cli(&[
        "inspect",
        book,
        "--chapters",
        "2",
        "--assets",
        "/does/not/exist",
    ]));
    assert!(!text.contains("First prose") && text.contains("Second prose"));
    let preview = success(cli(&[
        "preview",
        book,
        "--dry-run",
        "--chapters",
        "2",
        "--words",
        "3",
    ]));
    assert!(
        preview.contains("2. Second chapter  (3 words") && preview.contains("1 chapters, 3 words")
    );
    assert!(!preview.contains("First chapter"));
    assert!(preview.contains("at 1.25x"));
    assert!(!cli(&["inspect", book, "--chapters", "3"]).status.success());
    assert!(!cli(&["inspect", book, "--exclude-chapters", "1-2"])
        .status
        .success());
}

#[test]
fn global_assets_option_before_subcommand() {
    let d = tempfile::tempdir().unwrap();
    let text = success(cli(&["--assets", d.path().to_str().unwrap(), "voices"]));
    assert!(text.contains("no voices"));
    for voice in ["af_bella", "bm_george"] {
        fs::write(d.path().join(format!("{voice}.bin")), []).unwrap();
    }
    let text = success(cli(&["--assets", d.path().to_str().unwrap(), "voices"]));
    assert_eq!(text.matches("(default)").count(), 1);
    assert!(text
        .lines()
        .any(|s| s.contains("af_bella") && s.contains("(default)")));
}

#[test]
#[cfg(unix)]
fn failed_encoder_keeps_checkpoint_and_existing_outputs() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    let cp = checkpoint(d.path());
    let bin = d.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let fake = bin.join("ffmpeg");
    fs::write(
        &fake,
        "#!/bin/sh\necho deliberate-encoder-failure >&2\nexit 29\n",
    )
    .unwrap();
    fs::set_permissions(fake, fs::Permissions::from_mode(0o755)).unwrap();
    let old = d.path().join("fixture.m4b");
    fs::write(&old, b"previous audio").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_lector"))
        .env("PATH", bin)
        .args([
            "reencode",
            cp.to_str().unwrap(),
            "-o",
            d.path().to_str().unwrap(),
            "--no-cover",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("deliberate-encoder-failure"));
    assert_eq!(fs::read(old).unwrap(), b"previous audio");
    assert_eq!(fs::metadata(cp.join("audio.s16")).unwrap().len(), 48000);
    assert!(cp.join("timed.jsonl").exists());
}

#[test]
fn reencode_never_repairs_damaged_checkpoints() {
    for damage in ["missing", "empty", "torn", "extra", "mismatch"] {
        let d = tempfile::tempdir().unwrap();
        let cp = checkpoint(d.path());
        let log = cp.join("timed.jsonl");
        let pcm = cp.join("audio.s16");
        match damage {
            "missing" => fs::remove_file(&log).unwrap(),
            "empty" => fs::write(&log, b"").unwrap(),
            "torn" => fs::OpenOptions::new()
                .append(true)
                .open(&log)
                .unwrap()
                .write_all(b"{")
                .unwrap(),
            "extra" => fs::write(&pcm, vec![0; 48001]).unwrap(),
            _ => fs::write(
                &log,
                fs::read_to_string(&log).unwrap().replace("Hello", "Other"),
            )
            .unwrap(),
        }
        let before = (fs::read(&pcm).unwrap(), fs::read(&log).ok());
        let out = cli(&[
            "reencode",
            cp.to_str().unwrap(),
            "-o",
            d.path().to_str().unwrap(),
        ]);
        assert!(!out.status.success(), "{damage}");
        assert_eq!(
            (fs::read(&pcm).unwrap(), fs::read(&log).ok()),
            before,
            "{damage}"
        );
        assert!(!cp.join("meta.ff").exists());
        assert!(!d.path().join("fixture.m4b").exists());
    }
}

#[test]
#[ignore = "requires ffmpeg and ffprobe; CI runs tool tests separately"]
fn reencode_without_model_scales_chapters_and_exports() {
    let d = tempfile::tempdir().unwrap();
    let cp = checkpoint(d.path());
    fs::write(cp.join("meta.ff"), b"original").unwrap();
    success(cli(&[
        "--assets",
        "/does/not/exist",
        "reencode",
        cp.to_str().unwrap(),
        "-o",
        d.path().to_str().unwrap(),
        "--speed",
        "2",
        "--no-cover",
        "--export-timings",
    ]));
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_chapters",
            "-show_format",
            "-of",
            "json",
        ])
        .arg(d.path().join("fixture.m4b"))
        .output()
        .unwrap();
    let info: serde_json::Value = serde_json::from_str(&success(probe)).unwrap();
    assert_eq!(info["chapters"][0]["end_time"], "0.500000");
    assert_eq!(info["format"]["tags"]["comment"], "Lector/1 2 test");
    let audio = d.path().join("fixture.m4b");
    let book = Listener::start(&audio).book();
    assert_eq!(book["voice"], "test");
    assert_eq!(book["encoded_speed"], 2.0);
    assert_eq!(book["initial_speed"], 2.0);
    assert_eq!(book["lines"][0][0]["end_s"], 0.5);
    let words: serde_json::Value =
        serde_json::from_slice(&fs::read(d.path().join("fixture.json")).unwrap()).unwrap();
    assert_eq!(words[0]["end_s"], 0.5);
    assert!(fs::read_to_string(d.path().join("fixture.srt"))
        .unwrap()
        .contains("00:00:00,500"));
    assert!(cp.join("audio.s16").exists());
    assert_eq!(fs::read(cp.join("meta.ff")).unwrap(), b"original");
    let again = [
        "reencode",
        cp.to_str().unwrap(),
        "-o",
        d.path().to_str().unwrap(),
    ];
    success(cli(&again));
    let json = d.path().join("fixture.json");
    let words: serde_json::Value = serde_json::from_slice(&fs::read(&json).unwrap()).unwrap();
    assert_eq!(words[0]["end_s"], 0.8);
    assert!(fs::read_to_string(d.path().join("fixture.srt"))
        .unwrap()
        .contains("00:00:00,800"));
    fs::remove_file(&json).unwrap();
    let book = Listener::start(&audio).book();
    assert_eq!(book["encoded_speed"], 1.25);
    assert_eq!(book["lines"][0][0]["end_s"], 0.8);
    let original = fs::read(&audio).unwrap();
    fs::write(&json, b"manual changes").unwrap();
    assert!(!cli(&again).status.success());
    assert_eq!(fs::read(json).unwrap(), b"manual changes");
    assert_eq!(fs::read(audio).unwrap(), original);
}

#[test]
#[ignore = "requires Poppler; CI runs tool tests separately"]
fn invalid_pdf_reports_parser_failure() {
    let d = tempfile::tempdir().unwrap();
    let input = d.path().join("invalid.pdf");
    fs::write(&input, b"not a PDF").unwrap();
    let result = cli(&[input.to_str().unwrap(), "--dry-run"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("pdftotext failed"));
}

#[test]
#[cfg(unix)]
fn calibre_conversion_uses_private_cleaned_temp_directories() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    let converted = d.path().join("converted.epub");
    epub(&converted);
    let input = d.path().join("book.mobi");
    fs::write(&input, b"fixture").unwrap();
    let fake = d.path().join("ebook-convert");
    fs::write(&fake, "#!/bin/sh\nif [ \"$1\" = --version ]; then exit 0; fi\nprintf '%s' \"$2\" > \"$LECTOR_TEST_PATH\"\n/bin/cp \"$LECTOR_TEST_EPUB\" \"$2\"\n").unwrap();
    fs::set_permissions(fake, fs::Permissions::from_mode(0o755)).unwrap();
    let recorded = d.path().join("path.txt");
    let mut paths = vec![];
    for _ in 0..2 {
        let out = Command::new(env!("CARGO_BIN_EXE_lector"))
            .env("PATH", d.path())
            .env("LECTOR_TEST_PATH", &recorded)
            .env("LECTOR_TEST_EPUB", &converted)
            .args(["inspect", input.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(success(out).contains("First prose"));
        let path = fs::read_to_string(&recorded).unwrap();
        assert!(!Path::new(&path).parent().unwrap().exists());
        paths.push(path);
    }
    assert_ne!(paths[0], paths[1]);
}

#[test]
fn oversized_epub_entry_is_rejected_before_parsing() {
    let d = tempfile::tempdir().unwrap();
    let book = d.path().join("bomb.epub");
    let mut zip = zip::ZipWriter::new(fs::File::create(&book).unwrap());
    zip.start_file(
        "huge.txt",
        zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated),
    )
    .unwrap();
    let chunk = vec![b'x'; 1024 * 1024];
    for _ in 0..65 {
        zip.write_all(&chunk).unwrap();
    }
    zip.finish().unwrap();
    let result = cli(&["inspect", book.to_str().unwrap()]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("64 MiB"));
}

#[test]
fn epub2_ncx_chapter_anchors() {
    use std::io::Read;
    let d = tempfile::tempdir().unwrap();
    let book = d.path().join("book.epub");
    epub(&book);
    let mut archive = zip::ZipArchive::new(fs::File::open(&book).unwrap()).unwrap();
    let mut entries = vec![];
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).unwrap();
        let name = entry.name().unwrap().into_owned();
        let mut content = String::new();
        entry.read_to_string(&mut content).unwrap();
        if name == "OPS/book.opf" {
            content = content
                .replace("version=\"3.0\"", "version=\"2.0\"")
                .replace(
                    "href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"",
                    "href=\"toc.ncx\" media-type=\"application/x-dtbncx+xml\"",
                )
                .replace("<spine><itemref idref=\"nav\"/>", "<spine toc=\"nav\">");
        }
        entries.push((name, content));
    }
    drop(archive);
    entries.push(("OPS/toc.ncx".into(), r##"<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1"><head/><docTitle><text>Fixture</text></docTitle><navMap><navPoint id="a" playOrder="1"><navLabel><text>NCX first</text></navLabel><content src="body.xhtml#one"/></navPoint><navPoint id="b" playOrder="2"><navLabel><text>NCX second</text></navLabel><content src="body.xhtml#two"/></navPoint></navMap></ncx>"##.into()));
    let mut zip = zip::ZipWriter::new(fs::File::create(&book).unwrap());
    for (name, content) in entries {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(content.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    let result = success(cli(&[book.to_str().unwrap(), "--dry-run"]));
    assert!(
        result.contains("NCX first")
            && result.contains("NCX second")
            && result.contains("2 chapters")
    );
}

#[test]
#[ignore = "requires Poppler; CI runs tool tests separately"]
fn pdf_text_and_heading_extraction() {
    let d = tempfile::tempdir().unwrap();
    let input = d.path().join("book.pdf");
    let content = "BT /F1 20 Tf 72 740 Td (Chapter One) Tj /F1 12 Tf 0 -30 Td (Hello from a simple PDF page with enough body text.) Tj ET";
    let objects = ["<< /Type /Catalog /Pages 2 0 R >>".into(), "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(), "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".into(), "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(), format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len())];
    let mut pdf = String::from("%PDF-1.4\n");
    let mut offsets = vec![];
    for (i, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.push_str(&format!("{} 0 obj\n{object}\nendobj\n", i + 1));
    }
    let xref = pdf.len();
    pdf.push_str("xref\n0 6\n0000000000 65535 f \n");
    for offset in offsets {
        pdf.push_str(&format!("{offset:010} 00000 n \n"));
    }
    pdf.push_str(&format!(
        "trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
    ));
    fs::write(&input, pdf).unwrap();
    let text = success(cli(&["inspect", input.to_str().unwrap()]));
    assert!(text.contains("Hello from a simple PDF page"));
    let plan = success(cli(&[input.to_str().unwrap(), "--dry-run"]));
    assert!(plan.contains("Chapter One") && plan.contains("1 chapters"));
}

#[test]
fn live_listener_follows_only_verified_commits_and_keeps_snapshot_ranges() {
    use serde_json::json;
    use sha2::{Digest, Sha256};
    let d = tempfile::tempdir().unwrap();
    let lock = fs::File::create(d.path().join(".live.lock")).unwrap();
    lock.try_lock().unwrap();
    let dir = d.path().join(".live.ckpt");
    fs::create_dir(&dir).unwrap();
    let passage = |chapter, text| {
        json!({
            "chapter":chapter, "paragraph":1, "first_word":chapter,
            "speech":{"spoken":[text],"phonemes":"a","timing":{"spans":[[0,1]]}}
        })
    };
    let plan = json!({
        "version":4, "engine":"test", "frontend":"misaki", "title":"Live",
        "units":["One","Two"], "chapters":[[0,"First"],[1,"Second"]],
        "prepared":[passage(1,"One"),passage(2,"Two")]
    })
    .to_string();
    fs::write(dir.join("plan.json"), &plan).unwrap();
    let mut audio = fs::File::create(dir.join("audio.s16")).unwrap();
    let mut journal = fs::File::create(dir.join("timed.jsonl")).unwrap();
    let record = |index: usize, text: &str, data: &[u8]| {
        json!({
            "samples":24000, "timed":[{"text":text,"start_s":0.0,"end_s":1.0}],
            "commit":{"plan":format!("{:x}",Sha256::digest(&plan)), "index":index,
                      "offset":24000*index, "pcm_sha256":format!("{:x}",Sha256::digest(data))}
        })
    };
    let server = Listener::start(&dir);
    assert_eq!(server.book()["units"], 0);
    assert!(server.request("GET", "audio", "").0.contains("404"));
    let first = [1; 48000];
    audio.write_all(&first).unwrap();
    write!(journal, "{}", record(0, "One", &first)).unwrap();
    // Even valid JSON is invisible before its terminating newline.
    assert!(server
        .request("GET", "book.json?after=0", "")
        .0
        .contains("204"));
    writeln!(journal).unwrap();
    let intro = server.book();
    assert_eq!(intro["duration"], 1.);
    assert_eq!(intro["units"], 1);
    assert_eq!(intro["total"], 2);
    assert_eq!(intro["chapters"].as_array().unwrap().len(), 1);
    server.bookmark(r#"{"position":0.5,"speed":1.5,"revision":1}"#, 204);
    let second = [2; 48000];
    audio.write_all(&second).unwrap();
    assert!(server.request("GET", "audio?units=2", "").0.contains("404"));
    assert!(server
        .request("GET", "audio", "Range: bytes=48044-\r\n")
        .0
        .contains("416"));
    let good = journal.metadata().unwrap().len();
    writeln!(journal, "{}", record(1, "Two", &first)).unwrap();
    assert!(server
        .request("GET", "book.json?after=1", "")
        .0
        .contains("500"));
    assert!(journal.metadata().unwrap().len() > good);
    assert!(server.request("GET", "audio?units=2", "").0.contains("404"));
    // Simulate the writer restoring the bad record. Readers never repair it.
    journal.set_len(good).unwrap();
    use std::io::{Seek, SeekFrom};
    journal.seek(SeekFrom::End(0)).unwrap();
    writeln!(journal, "{}", record(1, "Two", &second)).unwrap();
    let delta = server.json("book.json?after=1");
    assert_eq!(delta["lines"].as_array().unwrap().len(), 1);
    assert_eq!(delta["lines"][0][0]["text"], "Two");
    assert_eq!(delta["lines"][0][0]["start_s"], 1.);
    assert_eq!(delta["chapters"][1]["start"], 1.);
    assert_eq!(delta["duration"], 2.);
    assert_eq!(delta["units"], 2);
    assert!(server
        .request("GET", "book.json?after=3", "")
        .0
        .contains("404"));
    for (n, size, value) in [(1, 48044, 1), (2, 96044, 2)] {
        let (head, tail) =
            server.request("GET", &format!("audio?units={n}"), "Range: bytes=-4\r\n");
        assert!(head.contains(&format!("/{size}\r\n")));
        assert_eq!(tail, [value; 4]);
    }
    assert_eq!(
        Listener::start(&dir).json("bookmark"),
        json!({"position":0.5,"speed":1.5})
    );
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(
        server
            .request("GET", "audio?units=2", "Range: bytes=-4\r\n")
            .1,
        [2; 4]
    );
}
