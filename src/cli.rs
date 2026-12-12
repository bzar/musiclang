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
//! `--ast` is a debug mode (Step 9 of `plan.md`): it dumps the parsed MUL
//! AST and the compiled MIL as text to stdout instead of compiling, and
//! cannot be combined with `--from-mil`.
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

    /// Debug: dump the MUL AST and compiled MIL as text to stdout instead
    /// of compiling (takes precedence over `--to-mil`; cannot be combined
    /// with `--from-mil`).
    #[arg(long)]
    pub ast: bool,

    /// Output file. Writes to stdout when `-`.
    #[arg(short, long)]
    pub output: Option<PathBuf>,
}

/// Compile job selected from the CLI switches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Job {
    /// MUL in, MIL text out (`--to-mil`).
    MulToMil,
    /// MUL in, MIDI out (no switches).
    MulToMidi,
    /// MIL in, MIDI out (`--from-mil`).
    MilToMidi,
}

/// Where compiled output is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    /// A file on disk.
    File(PathBuf),
    /// Standard output.
    Stdout,
}

/// Fully resolved compile job: what to read, what to write, what to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// `None` means read from stdin.
    pub input: Option<PathBuf>,
    pub output: Output,
    pub job: Job,
    /// Debug dump mode (`--ast`): output the MUL AST + compiled MIL text
    /// instead of the job's result.
    pub ast: bool,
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
    if args.ast && args.from_mil {
        return Err("--ast dumps the MUL AST; it cannot be combined with --from-mil".into());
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
        // The AST dump is debug output: it goes to stdout even when the
        // input is a file, so no generated file appears by default.
        None if args.ast => Output::Stdout,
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
        ast: args.ast,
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

/// CLI entry point: parse arguments and map results to exit codes.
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
    let output = if plan.ast {
        dump_ast(&input)?
    } else {
        compile(plan.job, &input)?
    };
    write_output(&plan.output, &output)
}

/// Compile dispatch: parse the input in the job's source format and produce
/// the job's output bytes. All three jobs share the MIL middle stage; only
/// the endpoints differ (Step 8 of plan.md lands the MUL front end here).
/// MUL inputs are parsed with the built-in prelude loaded (Step 3 of
/// functions-plan.md); `--from-mil` is unaffected.
fn compile(job: Job, input: &[u8]) -> Result<Vec<u8>, String> {
    let text = as_text(input)?;
    match job {
        Job::MulToMil => {
            let mul = crate::mul::parser::parse_with_prelude(text)?;
            let mil = crate::mil::Mil::new(crate::mul_mil::compile(&mul));
            Ok(crate::mil::emit::emit(&mil).into_bytes())
        }
        Job::MulToMidi => {
            let mul = crate::mul::parser::parse_with_prelude(text)?;
            let mil = crate::mil::Mil::new(crate::mul_mil::compile(&mul));
            Ok(crate::mil_midi::compile(&mil).to_smf())
        }
        Job::MilToMidi => {
            let mil = crate::mil::parser::parse(text)?;
            Ok(crate::mil_midi::compile(&mil).to_smf())
        }
    }
}

/// Debug dump (`--ast`, Step 9 of plan.md): the parsed MUL AST in Rust
/// `Debug` form, followed by the compiled MIL as text. Parses with the
/// prelude loaded, like the compile jobs.
fn dump_ast(input: &[u8]) -> Result<Vec<u8>, String> {
    let text = as_text(input)?;
    let mul = crate::mul::parser::parse_with_prelude(text)?;
    let mil = crate::mil::Mil::new(crate::mul_mil::compile(&mul));
    Ok(format!("AST:\n{mul:#?}\nMIL:\n{}", crate::mil::emit::emit(&mil)).into_bytes())
}

/// Validate input bytes as UTF-8 text.
fn as_text(input: &[u8]) -> Result<&str, String> {
    std::str::from_utf8(input).map_err(|e| format!("input is not valid UTF-8: {e}"))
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
        Some(path) => fs::read(path).map_err(|e| format!("failed to read {}: {e}", path.display())),
    }
}

fn write_output(output: &Output, data: &[u8]) -> Result<(), String> {
    match output {
        Output::Stdout => std::io::stdout()
            .write_all(data)
            .map_err(|e| format!("failed to write stdout: {e}")),
        Output::File(path) => {
            fs::write(path, data).map_err(|e| format!("failed to write {}: {e}", path.display()))
        }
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

    #[test]
    fn ast_dump_goes_to_stdout_even_with_a_file_input() {
        let plan = plan(&parse(&["mlc", "--ast", "song.mul"])).unwrap();
        assert!(plan.ast);
        // Debug output never creates a generated file by default.
        assert_eq!(plan.output, Output::Stdout);
    }

    #[test]
    fn ast_honors_an_output_override() {
        let plan = plan(&parse(&["mlc", "--ast", "-o", "dump.txt", "song.mul"])).unwrap();
        assert!(plan.ast);
        assert_eq!(plan.output, Output::File("dump.txt".into()));
    }

    #[test]
    fn ast_with_to_mil_is_allowed_and_wins() {
        // `--ast` subsumes `--to-mil` (it dumps the MIL too), so it is not
        // an error; the dump replaces the job's output.
        let plan = plan(&parse(&["mlc", "--ast", "--to-mil", "song.mul"])).unwrap();
        assert!(plan.ast);
        assert_eq!(plan.output, Output::Stdout);
    }

    #[test]
    fn ast_with_from_mil_is_rejected() {
        // The dump needs a MUL AST; MIL input has none.
        let args = parse(&["mlc", "--ast", "--from-mil", "song.mil"]);
        assert!(plan(&args).is_err());
    }
}
