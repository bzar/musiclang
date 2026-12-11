//! Command-line interface: argument parsing, I/O, and compile dispatch.
//!
//! The compilers themselves are sans-io and live in [`crate::mul_mil`] and
//! [`crate::mil_midi`]; this module owns all file/stdio access.
//!
//! The compile job is fully explicit (plan.md decisions): `--to-mil` is
//! MUL -> MIL, `--from-mil` is MIL -> MIDI, no switches is MUL -> MIDI,
//! and both switches together is an error. File extensions are not
//! inspected. Default output names append the output extension to the
//! input name (`song.mul` -> `song.mul.mid`); stdin compiles to stdout.
//!
//! Exit codes: 0 on success, 1 on compile or I/O errors (message on
//! stderr), 2 on usage errors (clap).

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;

#[derive(Parser, Debug)]
#[command(name = "mlc", version, about = "MusicLang compiler")]
pub struct Args {
    /// Input file to compile. Reads from stdin when omitted or `-`.
    pub input: Option<PathBuf>,

    /// Input is MIL: compile MIL to MIDI.
    #[arg(long)]
    pub from_mil: bool,

    /// Output is MIL: compile MUL to MIL.
    #[arg(long)]
    pub to_mil: bool,

    /// Output file. Writes to stdout when `-`.
    #[arg(short, long)]
    pub output: Option<PathBuf>,
}

/// Compile job selected from the CLI switches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Job {
    MulToMil,
    MulToMidi,
    MilToMidi,
}

/// Where compiled output is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    File(PathBuf),
    Stdout,
}

/// Fully resolved compile job: what to read, what to write, what to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// `None` means read from stdin.
    pub input: Option<PathBuf>,
    pub output: Output,
    pub job: Job,
}

/// Resolve CLI arguments into a [`Plan`]. Pure and unit-testable.
///
/// The job is fully explicit: `--to-mil` is MUL -> MIL, `--from-mil` is
/// MIL -> MIDI, no switches is MUL -> MIDI, and both switches together is
/// an error. File extensions are not inspected.
pub fn plan(args: &Args) -> Result<Plan, String> {
    if args.from_mil && args.to_mil {
        return Err("--from-mil and --to-mil cannot be combined".into());
    }
    let job = match (args.from_mil, args.to_mil) {
        (true, false) => Job::MilToMidi,
        (false, true) => Job::MulToMil,
        // No switches: MUL in, MIDI out.
        (false, false) => Job::MulToMidi,
        (true, true) => unreachable!("flag combination rejected above"),
    };

    // No input file, or `-`: read from stdin.
    let input = match args.input.as_deref() {
        None => None,
        Some(p) if p.as_os_str() == "-" => None,
        Some(p) => Some(p.to_path_buf()),
    };

    let output = match args.output.as_deref() {
        Some(o) if o.as_os_str() == "-" => Output::Stdout,
        Some(path) => Output::File(path.to_path_buf()),
        None => match input.as_deref() {
            // No input file: stdin in, stdout out.
            None => Output::Stdout,
            Some(path) => Output::File(default_output_path(path, job)),
        },
    };

    Ok(Plan {
        input,
        output,
        job,
    })
}

/// Default output path: input file name with the output extension appended
/// (`song.mul` -> `song.mul.mid`). Appending instead of replacing avoids
/// clobbering the input file (e.g. `--to-mil song.mil` -> `song.mil.mil`).
fn default_output_path(input: &Path, job: Job) -> PathBuf {
    let ext = match job {
        Job::MulToMil => "mil",
        Job::MulToMidi | Job::MilToMidi => "mid",
    };
    let mut name = input.as_os_str().to_os_string();
    name.push(".");
    name.push(ext);
    PathBuf::from(name)
}

pub fn main() -> ExitCode {
    let args = Args::parse();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &Args) -> Result<(), String> {
    let plan = plan(args)?;
    let input = read_input(plan.input.as_deref())?;
    let output = compile(plan.job, &input)?;
    write_output(&plan.output, &output)
}

/// Compile dispatch: parse the input in the job's source format and produce
/// the job's output bytes. All three jobs share the MIL middle stage; only
/// the endpoints differ (Step 8 of plan.md lands the MUL front end here).
fn compile(job: Job, input: &[u8]) -> Result<Vec<u8>, String> {
    let text =
        std::str::from_utf8(input).map_err(|e| format!("input is not valid UTF-8: {e}"))?;
    match job {
        Job::MulToMil => {
            let mul = crate::mul::parser::parse(text)?;
            let mil = crate::mil::Mil::new(crate::mul_mil::compile(&mul));
            Ok(crate::mil::emit::emit(&mil).into_bytes())
        }
        Job::MulToMidi => {
            let mul = crate::mul::parser::parse(text)?;
            let mil = crate::mil::Mil::new(crate::mul_mil::compile(&mul));
            Ok(crate::mil_midi::compile(&mil).to_smf())
        }
        Job::MilToMidi => {
            let mil = crate::mil::parser::parse(text)?;
            Ok(crate::mil_midi::compile(&mil).to_smf())
        }
    }
}

fn read_input(input: Option<&Path>) -> Result<Vec<u8>, String> {
    match input {
        None => {
            let mut buf = Vec::new();
            std::io::stdin()
                .read_to_end(&mut buf)
                .map_err(|e| format!("failed to read stdin: {e}"))?;
            Ok(buf)
        }
        Some(path) => fs::read(path)
            .map_err(|e| format!("failed to read {}: {e}", path.display())),
    }
}

fn write_output(output: &Output, data: &[u8]) -> Result<(), String> {
    match output {
        Output::Stdout => std::io::stdout()
            .write_all(data)
            .map_err(|e| format!("failed to write stdout: {e}")),
        Output::File(path) => fs::write(path, data)
            .map_err(|e| format!("failed to write {}: {e}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Args {
        Args::try_parse_from(args).expect("valid args")
    }

    #[test]
    fn no_flags_is_mul_to_midi() {
        let plan = plan(&parse(&["mlc", "song.mul"])).unwrap();
        assert_eq!(plan.input, Some("song.mul".into()));
        assert_eq!(plan.job, Job::MulToMidi);
        assert_eq!(plan.output, Output::File("song.mul.mid".into()));
    }

    #[test]
    fn to_mil_compiles_mul_to_mil() {
        let plan = plan(&parse(&["mlc", "--to-mil", "song.mul"])).unwrap();
        assert_eq!(plan.job, Job::MulToMil);
        assert_eq!(plan.output, Output::File("song.mul.mil".into()));
    }

    #[test]
    fn from_mil_compiles_mil_to_midi() {
        let plan = plan(&parse(&["mlc", "--from-mil", "song.mil"])).unwrap();
        assert_eq!(plan.job, Job::MilToMidi);
        assert_eq!(plan.output, Output::File("song.mil.mid".into()));
    }

    #[test]
    fn both_flags_is_rejected() {
        let args = parse(&["mlc", "--from-mil", "--to-mil", "song.mul"]);
        assert!(plan(&args).is_err());
    }

    #[test]
    fn extensions_are_not_inspected() {
        // The switches decide the job; any extension (or none) is fine.
        let txt = plan(&parse(&["mlc", "--from-mil", "song.txt"])).unwrap();
        assert_eq!(txt.job, Job::MilToMidi);
        assert_eq!(txt.output, Output::File("song.txt.mid".into()));

        let bare = plan(&parse(&["mlc", "song"])).unwrap();
        assert_eq!(bare.job, Job::MulToMidi);
        assert_eq!(bare.output, Output::File("song.mid".into()));
    }

    #[test]
    fn stdin_defaults_to_stdout() {
        let plan = plan(&parse(&["mlc"])).unwrap();
        assert_eq!(plan.input, None);
        assert_eq!(plan.job, Job::MulToMidi);
        assert_eq!(plan.output, Output::Stdout);
    }

    #[test]
    fn stdin_dash_is_stdin() {
        let plan = plan(&parse(&["mlc", "-"])).unwrap();
        assert_eq!(plan.input, None);
        assert_eq!(plan.output, Output::Stdout);
    }

    #[test]
    fn stdin_with_to_mil_is_mul_to_mil_stdout() {
        let plan = plan(&parse(&["mlc", "--to-mil"])).unwrap();
        assert_eq!(plan.job, Job::MulToMil);
        assert_eq!(plan.output, Output::Stdout);
    }

    #[test]
    fn stdin_with_from_mil_is_mil_to_midi_stdout() {
        let plan = plan(&parse(&["mlc", "--from-mil"])).unwrap();
        assert_eq!(plan.job, Job::MilToMidi);
        assert_eq!(plan.output, Output::Stdout);
    }

    #[test]
    fn output_override() {
        let plan = plan(&parse(&["mlc", "-o", "out.bin", "song.mul"])).unwrap();
        assert_eq!(plan.output, Output::File("out.bin".into()));
    }

    #[test]
    fn output_dash_is_stdout() {
        let plan = plan(&parse(&["mlc", "-o", "-", "song.mul"])).unwrap();
        assert_eq!(plan.output, Output::Stdout);
    }
}