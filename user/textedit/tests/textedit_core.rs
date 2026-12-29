//! Core unit & integration tests for `textedit`: syntax highlighting, storage,
//! crash recovery, literal & regex search/replace, document helpers, and config.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use fe_ui::EditBuffer;
use textedit::config::{EditorConfig, LaunchArgs};
use textedit::document::{Document, count_words_buffer, wrap_line_ranges};
use textedit::search::{CompiledQuery, SearchOptions, SearchWorker};
use textedit::storage::{
    Encoding, LineEnding, atomic_save_buffer, decode_bytes, load_file, remove_recovery_snapshot,
    scan_recovery_dir, write_recovery_snapshot,
};
use textedit::syntax::{
    ALL_LANGUAGES, Language, LineState, SyntaxCache, Token, TokenKind, tokenize_line,
};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "ferrite_textedit_core_{tag}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn p(&self, rel: &str) -> String {
        self.path.join(rel).to_string_lossy().into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn buf_text(buf: &EditBuffer) -> String {
    buf.slice_to_string(0..buf.len_bytes())
}

#[test]
fn syntax_detection_highlighting_and_multiline_state_cache() {
    assert_eq!(Language::detect(Some("src/main.rs"), None), Language::Rust);
    assert_eq!(Language::detect(Some("script.py"), None), Language::Python);
    assert_eq!(Language::detect(Some("data.json"), None), Language::Json);
    assert_eq!(Language::detect(Some("Cargo.toml"), None), Language::Toml);
    assert_eq!(
        Language::detect(Some("README.md"), None),
        Language::Markdown
    );
    assert_eq!(Language::detect(Some("init.c"), None), Language::C);
    assert_eq!(
        Language::detect(Some("tool"), Some("#!/usr/bin/env python3")),
        Language::Python
    );
    assert_eq!(
        Language::detect(Some("run"), Some("#!/bin/sh")),
        Language::Shell
    );

    // Every registered language must tokenize sample lines cleanly without panicking or OOB spans.
    let sample = "fn main() { /* multi\nline */ let s = \"hello\"; let n = 42; }\n";
    let mut toks: Vec<Token> = Vec::new();
    for lang in ALL_LANGUAGES {
        let mut st = LineState::initial();
        for line in sample.lines() {
            st = tokenize_line(lang, line, st, &mut toks);
            for t in &toks {
                assert!(t.start <= t.end && t.end <= line.len());
                assert!(line.is_char_boundary(t.start) && line.is_char_boundary(t.end));
            }
        }
    }

    // Rust nested block comments persist across lines and invalidate incrementally.
    let mut buf = EditBuffer::new();
    buf.set_text("/* outer\n/* inner */\nstill comment\n*/\nfn ok() -> i32 { 7 }\n");
    let mut cache = SyntaxCache::new(Language::Rust);
    let st2 = cache.state_at_line(&buf, 2);
    let line2 = buf.line_to_string(2).unwrap();
    tokenize_line(Language::Rust, &line2, st2, &mut toks);
    assert!(toks.iter().any(|t| t.kind == TokenKind::Comment));

    let st4 = cache.state_at_line(&buf, 4);
    let line4 = buf.line_to_string(4).unwrap();
    tokenize_line(Language::Rust, &line4, st4, &mut toks);
    assert!(toks.iter().any(|t| t.kind == TokenKind::Keyword));
    assert!(toks.iter().any(|t| t.kind == TokenKind::Number));

    // Invalidate from line 1 and re-query to ensure cache recomputes cleanly.
    cache.invalidate_from(1);
    let st4_again = cache.state_at_line(&buf, 4);
    assert_eq!(st4, st4_again);
}

#[test]
fn storage_decode_atomic_save_preserves_crlf_bom_permissions_and_no_trailing_nl() {
    let td = TempDir::new("storage");

    // UTF-8 BOM + CRLF + missing trailing newline.
    let crlf_path = td.p("win.txt");
    let raw_in = b"\xEF\xBB\xBFfirst line\r\nsecond line";
    fs::write(&crlf_path, raw_in).unwrap();
    fs::set_permissions(&crlf_path, fs::Permissions::from_mode(0o640)).unwrap();

    let loaded = load_file(&crlf_path).expect("load win.txt");
    assert_eq!(loaded.encoding, Encoding::Utf8Bom);
    assert_eq!(loaded.line_ending, LineEnding::CrLf);
    assert!(loaded.missing_trailing_newline);
    assert_eq!(loaded.text, "first line\nsecond line");

    let mut buf = EditBuffer::new();
    buf.set_text(&loaded.text);
    let stamp = atomic_save_buffer(&crlf_path, &buf, loaded.encoding, loaded.line_ending)
        .expect("atomic save");
    assert_eq!(stamp.size as usize, raw_in.len());
    assert_eq!(fs::read(&crlf_path).unwrap(), raw_in);
    let mode = fs::metadata(&crlf_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o640);

    // Latin-1 fallback decoding for non-UTF-8 text bytes.
    let (decoded, enc, le) = decode_bytes(b"caf\xE9\n");
    assert_eq!(enc, Encoding::Latin1);
    assert_eq!(le, LineEnding::Lf);
    assert_eq!(decoded, "caf\u{00E9}\n");

    // Crash recovery write -> scan -> remove roundtrip.
    let rec_dir = td.p("recovery");
    let mut rbuf = EditBuffer::new();
    rbuf.set_text("unsaved work line 1\nunsaved work line 2\n");
    let rec_path = write_recovery_snapshot(
        &rec_dir,
        "tab_1",
        Some("/tmp/notes.md"),
        "notes.md",
        Encoding::Utf8,
        LineEnding::Lf,
        &rbuf,
    )
    .expect("write recovery");
    let scanned = scan_recovery_dir(&rec_dir);
    assert_eq!(scanned.len(), 1);
    assert_eq!(scanned[0].title, "notes.md");
    assert_eq!(scanned[0].original_path.as_deref(), Some("/tmp/notes.md"));
    assert_eq!(
        scanned[0].text,
        "unsaved work line 1\nunsaved work line 2\n"
    );
    remove_recovery_snapshot(&rec_path);
    assert!(scan_recovery_dir(&rec_dir).is_empty());
}

#[test]
fn search_literal_whole_word_regex_captures_and_async_worker() {
    let mut buf = EditBuffer::new();
    buf.set_text("Alpha alpha alphabet\nfn calc_42(x: u32) -> u32 { x + 42 }\n");

    // Case-insensitive literal.
    let q = CompiledQuery::compile(
        "alpha",
        SearchOptions {
            regex: false,
            case_sensitive: false,
            whole_word: false,
        },
    )
    .unwrap();
    let (matches, truncated) = q.find_all(&buf);
    assert!(!truncated);
    assert_eq!(matches.len(), 3);

    // Whole word + case sensitive.
    let qw = CompiledQuery::compile(
        "alpha",
        SearchOptions {
            regex: false,
            case_sensitive: true,
            whole_word: true,
        },
    )
    .unwrap();
    let (wm, _) = qw.find_all(&buf);
    assert_eq!(wm.len(), 1);
    assert_eq!(wm[0].start, 6);
    assert_eq!(wm[0].end, 11);

    // Regex with capture group expansion.
    let qr = CompiledQuery::compile(
        r"([a-z]+)_(\d+)",
        SearchOptions {
            regex: true,
            case_sensitive: true,
            whole_word: false,
        },
    )
    .unwrap();
    let (rm, _) = qr.find_all(&buf);
    assert_eq!(rm.len(), 1);
    let slice = buf.slice_to_string(rm[0].start..rm[0].end);
    assert_eq!(slice, "calc_42");
    let expanded = qr.expand_replacement(&buf, rm[0], "$2::$1");
    assert_eq!(expanded, "42::calc");

    // Async SearchWorker completes and returns matching generation.
    let worker = SearchWorker::new(None);
    let search_gen = worker.submit(
        String::from("42"),
        SearchOptions {
            regex: false,
            case_sensitive: true,
            whole_word: false,
        },
        buf.clone(),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut got = None;
    while Instant::now() < deadline {
        if let Some(res) = worker.poll() {
            got = Some(res);
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let res = got.expect("SearchWorker should finish");
    assert_eq!(res.generation, search_gen);
    assert_eq!(res.matches.len(), 2);
}

#[test]
fn document_auto_indent_brackets_word_count_wrap_and_config() {
    let mut doc = Document::new_untitled(1, 1, false);
    doc.buffer
        .set_text("fn demo() {\n    let x = (1 + [2]);\n}");
    assert_eq!(count_words_buffer(&doc.buffer), 10);

    // Matching bracket check at `{` (byte 10).
    doc.buffer.set_cursor(10, false);
    let pair = doc.matching_bracket().expect("matching brace");
    assert_eq!(pair.open_or_near, 10);
    assert_eq!(pair.matched, doc.buffer.len_bytes() - 1);

    // Auto-indent after `{`.
    doc.buffer.set_text("if ok {");
    doc.buffer.set_cursor(7, false);
    assert!(doc.insert_newline_auto_indent(true, 4, true));
    assert_eq!(buf_text(&doc.buffer), "if ok {\n    ");

    // Soft-wrap splits long line cleanly on char boundaries.
    let ranges = wrap_line_ranges("abcdefghijklmnopqrstuvwxyz", 10, 4);
    assert_eq!(ranges.len(), 3);
    assert_eq!(ranges[0], (0, 10));
    assert_eq!(ranges[1], (10, 20));
    assert_eq!(ranges[2], (20, 26));

    // Config parse/format roundtrip and LaunchArgs parsing.
    let mut cfg = EditorConfig {
        font_size: 16,
        soft_wrap: true,
        show_whitespace: true,
        tab_width: 2,
        ..EditorConfig::default()
    };
    cfg.record_recent("/home/user/notes.md");
    let parsed = EditorConfig::parse(&cfg.format());
    assert_eq!(parsed.font_size, 16);
    assert!(parsed.soft_wrap);
    assert!(parsed.show_whitespace);
    assert_eq!(parsed.tab_width, 2);
    assert_eq!(parsed.recent_files, vec!["/home/user/notes.md"]);

    let args = LaunchArgs::parse(&["--read-only", "+42", "README.md"]).unwrap();
    assert!(args.read_only);
    assert_eq!(args.initial_line, Some(42));
    assert_eq!(args.files, vec!["README.md"]);
}

#[test]
fn round2_symlink_save_recovery_escaping_and_wrap_regressions() {
    let dir = TempDir::new("round2");

    // MUST 7: Atomic save preserves symlinks by writing to the resolved target.
    let target = dir.path.join("real_target.txt");
    let link = dir.path.join("link_to_target.txt");
    fs::write(&target, "original\n").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let buf = EditBuffer::from_text("updated via symlink\n");
    let link_s = link.to_string_lossy().into_owned();
    atomic_save_buffer(&link_s, &buf, Encoding::Utf8, LineEnding::Lf).expect("save via symlink");
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink(),
        "symlink must remain a symlink after atomic save"
    );
    assert_eq!(
        fs::read_to_string(&target).unwrap(),
        "updated via symlink\n"
    );

    // MUST 2: mark_saved preserves dirty flag when newer edits occurred during async save.
    let mut doc = Document::new_untitled(7, 1, false);
    doc.buffer.set_text("v1");
    doc.mark_edited(0);
    let rev1 = doc.edit_revision;
    doc.buffer.set_text("v2");
    doc.mark_edited(0);
    let rev2 = doc.edit_revision;
    assert_ne!(rev1, rev2);
    let stamp = textedit::storage::stat_disk(&link_s).expect("disk stamp");
    doc.mark_saved(link_s.clone(), stamp, rev1);
    assert!(
        doc.dirty,
        "document edited after async save snapshot must stay dirty"
    );
    doc.mark_saved(link_s.clone(), stamp, rev2);
    assert!(
        !doc.dirty,
        "document saved at latest revision must be clean"
    );

    // MUST 9: Recovery header percent-escaping preserves paths and titles containing \n, \r, %.
    let rec_dir = dir.path.join("rec_esc");
    let rec_dir_s = rec_dir.to_string_lossy().into_owned();
    let tricky_path = "/tmp/dir%20/caf\u{00e9}_\u{65e5}\u{672c}\u{8a9e}\nline\rname.txt";
    let tricky_title = "caf\u{00e9}_\u{65e5}\u{672c}\u{8a9e}\nline\r%title.txt";
    let rec_buf = EditBuffer::from_text("recovered body line 1\nline 2\n");
    let rec_path = write_recovery_snapshot(
        &rec_dir_s,
        "tricky_key",
        Some(tricky_path),
        tricky_title,
        Encoding::Utf8,
        LineEnding::Lf,
        &rec_buf,
    )
    .expect("write recovery with escaped headers");
    let entries = scan_recovery_dir(&rec_dir_s);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].original_path.as_deref(), Some(tricky_path));
    assert_eq!(entries[0].title, tricky_title);
    assert_eq!(entries[0].text, "recovered body line 1\nline 2\n");
    remove_recovery_snapshot(&rec_path);

    // MUST 9: Untitled recovery keys include a non-zero session nonce and differ across ids.
    let u1 = Document::new_untitled(1, 1, false);
    let u2 = Document::new_untitled(2, 2, false);
    assert!(u1.recovery_key().starts_with("untitled:"));
    assert_eq!(u1.recovery_key().matches(':').count(), 2);
    assert_ne!(u1.recovery_key(), u2.recovery_key());

    // MUST 10: wrap_line_ranges never panics on tab_width == 0 and recomputes tab width after wrap.
    let r0 = wrap_line_ranges("a\tb\tcdefghijkl", 8, 0);
    assert!(!r0.is_empty());
    let reconstructed: String = r0.iter().map(|&(s, e)| &"a\tb\tcdefghijkl"[s..e]).collect();
    assert_eq!(reconstructed, "a\tb\tcdefghijkl");
    // Line of 7 chars + tab + 5 chars with max_cols=8, tab_width=4:
    // After 7 chars, tab has width 1 (fits col 8); next char wraps.
    // After wrapping at col 8, leading '\t' on row 2 must be measured at col 0 (width 4, not stale width):
    // 4 + 4 = 8 fits on row 2; 4 + 5 = 9 wraps cleanly at the tab break.
    assert_eq!(
        wrap_line_ranges("abcdefgh\tabcd", 8, 4),
        vec![(0, 8), (8, 13)]
    );
    assert_eq!(
        wrap_line_ranges("abcdefgh\tabcde", 8, 4),
        vec![(0, 8), (8, 9), (9, 14)]
    );
}
