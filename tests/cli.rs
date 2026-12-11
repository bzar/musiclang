//! End-to-end CLI tests (Step 8 of `plan.md`).
//!
//! These drive the real `mlc` binary (cargo exposes it as
//! `CARGO_BIN_EXE_mlc`) and check the three jobs, the file and stdin/stdout
//! output paths, and error reporting with exit codes. Argument resolution
//! itself is unit-tested in `src/cli.rs`.

use std::io::Write;
use std::process::{Command, Stdio};

const TWINKLE_MUL: &str = include_str!("../examples/twinkle.mul");
const TWINKLE_MIL: &str = include_str!("../examples/twinkle.mil");

struct Run {
    stdout: Vec<u8>,
    stderr: String,
    success: bool,
}

impl Run {
    /// stdout as text (lossy is fine for assertions on text output).
    fn stdout_str(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

/// Run `mlc` with `args`, feeding it `stdin` and capturing both streams.
fn run(args: &[&str], stdin: &[u8]) -> Run {
    let mut child = Command::new(env!("CARGO_BIN_EXE_mlc"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn mlc");
    {
        let mut pipe = child.stdin.take().expect("stdin is piped");
        pipe.write_all(stdin).expect("failed to write stdin");
    } // Dropping the pipe closes it, so the child sees EOF on stdin.
    let out = child.wait_with_output().expect("failed to run mlc");
    Run {
        stdout: out.stdout,
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        success: out.status.success(),
    }
}

/// Assert the bytes form a plausible SMF: header magic, format 1, 64 ticks
/// per quarter note, and at least one track chunk.
fn assert_smf(bytes: &[u8]) {
    assert!(bytes.starts_with(b"MThd"), "missing MThd header");
    assert_eq!(&bytes[8..10], &1u16.to_be_bytes(), "expected format 1");
    assert_eq!(
        &bytes[12..14],
        &64u16.to_be_bytes(),
        "expected 64 ticks per quarter"
    );
    assert!(
        bytes.windows(4).any(|w| w == b"MTrk"),
        "missing MTrk chunk"
    );
}

// -- The three jobs ----------------------------------------------------------

#[test]
fn to_mil_from_file_matches_golden_fixture() {
    let run = run(&["--to-mil", "examples/twinkle.mul", "-o", "-"], b"");
    assert!(run.success, "stderr: {}", run.stderr);
    assert_eq!(run.stdout_str(), TWINKLE_MIL);
}

#[test]
fn from_mil_from_file_produces_midi() {
    let run = run(&["--from-mil", "examples/twinkle.mil", "-o", "-"], b"");
    assert!(run.success, "stderr: {}", run.stderr);
    assert_smf(&run.stdout);
}

#[test]
fn mul_to_midi_end_to_end() {
    // No switches: MUL in, MIDI out.
    let run = run(&["examples/twinkle.mul", "-o", "-"], b"");
    assert!(run.success, "stderr: {}", run.stderr);
    assert_smf(&run.stdout);
}

// -- stdin / stdout paths ----------------------------------------------------

#[test]
fn stdin_to_stdout_mul_to_mil() {
    let run = run(&["--to-mil"], TWINKLE_MUL.as_bytes());
    assert!(run.success, "stderr: {}", run.stderr);
    assert_eq!(run.stdout_str(), TWINKLE_MIL);
}

#[test]
fn stdin_to_stdout_mil_to_midi() {
    let run = run(&["--from-mil"], TWINKLE_MIL.as_bytes());
    assert!(run.success, "stderr: {}", run.stderr);
    assert_smf(&run.stdout);
}

#[test]
fn explicit_dash_input_and_output_is_stdin_to_stdout() {
    let run = run(&["-", "-o", "-"], TWINKLE_MUL.as_bytes());
    assert!(run.success, "stderr: {}", run.stderr);
    assert_smf(&run.stdout);
}

#[test]
fn default_output_appends_extension_to_input_name() {
    // Run in a temp dir so the generated file does not pollute the repo.
    let dir = std::env::temp_dir().join(format!("mlc-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = dir.join("song.mul");
    std::fs::write(&input, TWINKLE_MUL).unwrap();

    let run = run(&["--to-mil", input.to_str().unwrap()], b"");
    assert!(run.success, "stderr: {}", run.stderr);

    let expected = dir.join("song.mul.mil");
    let written = std::fs::read_to_string(&expected)
        .unwrap_or_else(|e| panic!("expected {}: {e}", expected.display()));
    assert_eq!(written, TWINKLE_MIL);

    std::fs::remove_file(&expected).unwrap();
    std::fs::remove_file(&input).unwrap();
    std::fs::remove_dir(&dir).unwrap();
}

// -- Error reporting ---------------------------------------------------------

#[test]
fn mul_parse_error_reports_line_and_column() {
    let run = run(&["--to-mil"], b"1 2 3\nxyz\n");
    assert!(!run.success);
    assert!(run.stderr.contains("parse error"), "stderr: {}", run.stderr);
    assert!(run.stderr.contains("line 2"), "stderr: {}", run.stderr);
}

#[test]
fn mil_parse_error_reports_line_and_column() {
    let run = run(&["--from-mil"], b"PUSH Tonic 5\nPUSH Bogus 1\n");
    assert!(!run.success);
    assert!(run.stderr.contains("parse error"), "stderr: {}", run.stderr);
    assert!(run.stderr.contains("line 2"), "stderr: {}", run.stderr);
}

#[test]
fn combining_both_flags_is_an_error() {
    let run = run(&["--from-mil", "--to-mil", "examples/twinkle.mul"], b"");
    assert!(!run.success);
    assert!(
        run.stderr.contains("cannot be combined"),
        "stderr: {}",
        run.stderr
    );
}

#[test]
fn missing_input_file_is_an_error() {
    let run = run(&["no/such/file.mul", "-o", "-"], b"");
    assert!(!run.success);
    assert!(
        run.stderr.contains("failed to read"),
        "stderr: {}",
        run.stderr
    );
}

#[test]
fn invalid_utf8_input_is_an_error() {
    let run = run(&["--to-mil"], &[0xff, 0xfe, 0x00]);
    assert!(!run.success);
    assert!(
        run.stderr.contains("not valid UTF-8"),
        "stderr: {}",
        run.stderr
    );
}
