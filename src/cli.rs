//! Command-line interface: argument parsing, I/O, and compile dispatch.
//!
//! The compilers themselves are sans-io and live in [`crate::mul_mil`] and
//! [`crate::mil_midi`]; this module owns all file/stdio access.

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

    /// Compile MUL to MIL text instead of MIDI.
    #[arg(long)]
    pub mil: bool,

    /// Output file. Writes to stdout when `-`.
    #[arg(short, long)]
    pub output: Option<PathBuf>,
}

/// Source format of the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputFormat {
    Mul,
    Mil,
}

/// Compile job selected from the input format and the `--mil` flag.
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
pub fn plan(args: &Args) -> Result<Plan, String> {
    // Stdin (omitted or `-`) defaults to MUL input (see plan.md decisions).
    let (input, input_format) = match args.input.as_deref() {
        None => (None, InputFormat::Mul),
        Some(p) if p.as_os_str() == "-" => (None, InputFormat::Mul),
        Some(p) => match p.extension().and_then(|e| e.to_str()) {
            Some("mul") => (Some(p.to_path_buf()), InputFormat::Mul),
            Some("mil") => (Some(p.to_path_buf()), InputFormat::Mil),
            Some(other) => return Err(format!("unsupported input extension: .{other}")),
            None => return Err(format!("input file has no extension: {}", p.display())),
        },
    };

    let job = match (input_format, args.mil) {
        (InputFormat::Mul, true) => Job::MulToMil,
        (InputFormat::Mul, false) => Job::MulToMidi,
        (InputFormat::Mil, false) => Job::MilToMidi,
        (InputFormat::Mil, true) => return Err("--mil cannot be used with MIL input".into()),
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

/// Default output path: input file name with the extension changed.
fn default_output_path(input: &Path, job: Job) -> PathBuf {
    let ext = match job {
        Job::MulToMil => "mil",
        Job::MulToMidi | Job::MilToMidi => "mid",
    };
    input.with_extension(ext)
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

/// Compile dispatch. Stubs until Steps 3–7 of plan.md land.
fn compile(job: Job, _input: &[u8]) -> Result<Vec<u8>, String> {
    match job {
        Job::MulToMil => todo!("Step 7: MUL -> MIL"),
        Job::MulToMidi => todo!("Steps 6-7, then 4: MUL -> MIL -> MIDI"),
        Job::MilToMidi => todo!("Steps 3-4: MIL -> MIDI"),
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
    fn mul_file_defaults_to_midi() {
        let plan = plan(&parse(&["mlc", "song.mul"])).unwrap();
        assert_eq!(plan.input, Some("song.mul".into()));
        assert_eq!(plan.job, Job::MulToMidi);
        assert_eq!(plan.output, Output::File("song.mid".into()));
    }

    #[test]
    fn mil_flag_emits_mil_text() {
        let plan = plan(&parse(&["mlc", "--mil", "song.mul"])).unwrap();
        assert_eq!(plan.job, Job::MulToMil);
        assert_eq!(plan.output, Output::File("song.mil".into()));
    }

    #[test]
    fn mil_file_compiles_to_midi() {
        let plan = plan(&parse(&["mlc", "song.mil"])).unwrap();
        assert_eq!(plan.job, Job::MilToMidi);
        assert_eq!(plan.output, Output::File("song.mid".into()));
    }

    #[test]
    fn mil_input_with_mil_flag_is_rejected() {
        assert!(plan(&parse(&["mlc", "--mil", "song.mil"])).is_err());
    }

    #[test]
    fn stdin_defaults_to_mul_to_stdout() {
        let plan = plan(&parse(&["mlc"])).unwrap();
        assert_eq!(plan.input, None);
        assert_eq!(plan.job, Job::MulToMidi);
        assert_eq!(plan.output, Output::Stdout);
    }

    #[test]
    fn stdin_with_mil_flag_is_mul_to_mil_stdout() {
        let plan = plan(&parse(&["mlc", "--mil"])).unwrap();
        assert_eq!(plan.job, Job::MulToMil);
        assert_eq!(plan.output, Output::Stdout);
    }

    #[test]
    fn output_override() {
        let plan = plan(&parse(&["mlc", "-o", "out.wav", "song.mul"])).unwrap();
        assert_eq!(plan.output, Output::File("out.wav".into()));
    }

    #[test]
    fn output_dash_is_stdout() {
        let plan = plan(&parse(&["mlc", "-o", "-", "song.mul"])).unwrap();
        assert_eq!(plan.output, Output::Stdout);
    }

    #[test]
    fn unknown_extension_is_rejected() {
        assert!(plan(&parse(&["mlc", "song.txt"])).is_err());
    }
}