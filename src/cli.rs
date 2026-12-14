//! Command-line interface: argument parsing, I/O, and compile dispatch.
//!
//! The compilers themselves are sans-io and live in [`crate::mul_mil`] and
//! [`crate::mil_midi`]; this module owns all file/stdio access.
//!
//! The compile job is fully explicit (plan.md decisions): `--to-mil` is
//! MUL -> MIL, `--from-mil` is MIL -> MIDI, no switches is MUL -> MIDI,
//! and both switches together is an error. `--from-soundfont` (roadmap.md)
//! is the odd one out: its input is a binary sf2 soundfont and its output
//! is MUL `let` definitions (one per preset), extracted by
//! [`crate::soundfont`]; it is exclusive with the other format switches.
//! File extensions are not inspected. Default output names append the
//! output extension to the input name (`song.mul` -> `song.mul.mid`);
//! stdin compiles to stdout.
//!
//! Several input files are accepted and processed in order
//! (roadmap.md multi-file processing): MUL files share one `let` scope,
//! so later files see earlier files' definitions, and the sources
//! compile as one program. Because several files have no single default
//! output name, `-o` is required then; `-` (stdin) cannot be mixed with
//! input files.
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
    /// Input files to compile, processed in order (MUL files share one
    /// `let` scope). Reads from stdin when omitted or `-`.
    pub inputs: Vec<PathBuf>,

    /// Input is MIL: compile MIL to MIDI.
    #[arg(long)]
    pub from_mil: bool,

    /// Output is MIL: compile MUL to MIL.
    #[arg(long)]
    pub to_mil: bool,

    /// Input is a SoundFont (sf2) file: output is a MUL file with one
    /// `let` definition per instrument preset (roadmap.md).
    #[arg(long)]
    pub from_soundfont: bool,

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
    /// SoundFont (sf2) in, MUL `let` definitions out (`--from-soundfont`).
    SoundfontToMul,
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
    /// The input sources in processing order; `None` means stdin. Exactly
    /// one stdin source is allowed, and only as the sole input.
    pub inputs: Vec<Option<PathBuf>>,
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
/// an error. `--from-soundfont` is exclusive with the other format
/// switches and takes exactly one soundfont file (or stdin). File
/// extensions are not inspected.
///
/// Multiple input files are processed in order as one program (MUL files
/// share one `let` scope). Since several files have no single default
/// output name, `-o` is required then; `-` (stdin) cannot be mixed with
/// input files.
pub fn plan(args: &Args) -> Result<Plan, String> {
    if args.from_mil && args.to_mil {
        return Err("--from-mil and --to-mil cannot be combined".into());
    }
    if args.from_soundfont && (args.from_mil || args.to_mil) {
        return Err("--from-soundfont cannot be combined with --from-mil or --to-mil".into());
    }
    if args.ast && args.from_mil {
        return Err("--ast dumps the MUL AST; it cannot be combined with --from-mil".into());
    }
    if args.ast && args.from_soundfont {
        return Err("--ast dumps the MUL AST; it cannot be combined with --from-soundfont".into());
    }
    let job = if args.from_soundfont {
        Job::SoundfontToMul
    } else {
        match (args.from_mil, args.to_mil) {
            (true, false) => Job::MilToMidi,
            (false, true) => Job::MulToMil,
            // No switches: MUL in, MIDI out.
            (false, false) => Job::MulToMidi,
            (true, true) => unreachable!("flag combination rejected above"),
        }
    };

    // Inputs: no files means stdin. `-` is stdin too, but stdin is a
    // single stream, so it cannot be mixed with input files.
    let dashes = args.inputs.iter().filter(|p| p.as_os_str() == "-").count();
    if dashes != 0 && dashes != args.inputs.len() {
        return Err("`-` (stdin) cannot be mixed with input files".into());
    }
    let inputs: Vec<Option<PathBuf>> = if args.inputs.is_empty() || dashes == args.inputs.len() {
        // No input file (or only `-`): read from stdin.
        vec![None]
    } else {
        args.inputs.iter().map(|p| Some(p.clone())).collect()
    };
    // A soundfont is one binary file: there is nothing to concatenate or
    // share across several (roadmap.md soundfont extraction).
    if args.from_soundfont && inputs.iter().flatten().count() > 1 {
        return Err("--from-soundfont takes exactly one soundfont file".into());
    }

    let output = match args.output.as_deref() {
        Some(o) if o.as_os_str() == "-" => Output::Stdout,
        Some(path) => Output::File(path.to_path_buf()),
        // The AST dump is debug output: it goes to stdout even when the
        // input is a file, so no generated file appears by default.
        None if args.ast => Output::Stdout,
        None => {
            // Several files compile as one program, but there is no single
            // input name to append the output extension to.
            if inputs.iter().filter(|i| i.is_some()).count() > 1 {
                return Err("multiple input files require an output (-o)".into());
            }
            match inputs.first() {
                // No input file: stdin in, stdout out.
                None => Output::Stdout,
                // Unreachable `Some(None)`: stdin is always the sole source.
                Some(Some(path)) => Output::File(default_output_path(path, job)),
                Some(None) => Output::Stdout,
            }
        }
    };

    Ok(Plan {
        inputs,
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
        Job::SoundfontToMul => "mul",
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
    let output = if plan.job == Job::SoundfontToMul {
        // sf2 input is binary: it skips the text path (and its UTF-8
        // validation) entirely.
        let bytes = read_soundfont(&plan.inputs)?;
        crate::soundfont::extract(&bytes)?.into_bytes()
    } else if plan.ast {
        let sources = read_sources(&plan.inputs)?;
        dump_ast(&sources)?
    } else {
        let sources = read_sources(&plan.inputs)?;
        compile(&plan.job, &sources)?
    };
    write_output(&plan.output, &output)
}

/// Read the soundfont input as raw bytes. The plan guarantees a single
/// source for `--from-soundfont` (stdin, or one file); sf2 files are
/// binary, so no UTF-8 validation applies.
fn read_soundfont(inputs: &[Option<PathBuf>]) -> Result<Vec<u8>, String> {
    match inputs.iter().flatten().next() {
        Some(path) => fs::read(path).map_err(|e| format!("failed to read {}: {e}", path.display())),
        None => {
            let mut buf = Vec::new();
            std::io::stdin()
                .read_to_end(&mut buf)
                .map_err(|e| format!("failed to read stdin: {e}"))?;
            Ok(buf)
        }
    }
}

/// Read every input source in order as `(name, text)` pairs. The name is
/// the file path (for error messages) or `-` for stdin.
fn read_sources(inputs: &[Option<PathBuf>]) -> Result<Vec<(String, String)>, String> {
    inputs
        .iter()
        .map(|input| match input {
            None => {
                let mut buf = Vec::new();
                std::io::stdin()
                    .read_to_end(&mut buf)
                    .map_err(|e| format!("failed to read stdin: {e}"))?;
                let text = as_text(&buf)?;
                Ok(("-".to_string(), text.to_string()))
            }
            Some(path) => {
                let bytes = fs::read(path)
                    .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
                let text = as_text(&bytes)?;
                Ok((path.display().to_string(), text.to_string()))
            }
        })
        .collect()
}

/// Compile dispatch: parse the sources in the job's source format and produce
/// the job's output bytes. All three jobs share the MIL middle stage; only
/// the endpoints differ (Step 8 of plan.md lands the MUL front end here).
/// MUL inputs are parsed with the built-in prelude loaded (Step 3 of
/// functions-plan.md) and share one `let` scope across files (roadmap.md
/// multi-file processing); `--from-mil` concatenates the parsed programs'
/// statements in order.
fn compile(job: &Job, sources: &[(String, String)]) -> Result<Vec<u8>, String> {
    match job {
        Job::MulToMil => {
            let mil = compile_mul(sources)?;
            Ok(crate::mil::emit::emit(&mil).into_bytes())
        }
        Job::MulToMidi => {
            let mil = compile_mul(sources)?;
            Ok(crate::mil_midi::compile(&mil).to_smf())
        }
        Job::MilToMidi => {
            let mil = compile_mil(sources)?;
            Ok(crate::mil_midi::compile(&mil).to_smf())
        }
        // Soundfont extraction has no text sources; `run` handles it before
        // the text path is reached.
        Job::SoundfontToMul => unreachable!("soundfont jobs are handled before compile"),
    }
}

/// Parse the MUL sources in order (shared `let` scope) and compile them as
/// one program.
fn compile_mul(sources: &[(String, String)]) -> Result<crate::mil::Mil, String> {
    let texts: Vec<(&str, &str)> = sources
        .iter()
        .map(|(name, text)| (name.as_str(), text.as_str()))
        .collect();
    let mul = crate::mul::parser::parse_with_prelude_multi(&texts)?;
    Ok(crate::mil::Mil::new(crate::mul_mil::compile(&mul)))
}

/// Parse the MIL sources in order and concatenate their statements into one
/// program.
fn compile_mil(sources: &[(String, String)]) -> Result<crate::mil::Mil, String> {
    let multi = sources.len() > 1;
    let mut statements = Vec::new();
    for (name, text) in sources {
        let mil = crate::mil::parser::parse(text)
            .map_err(|e| if multi { format!("{name}: {e}") } else { e })?;
        statements.extend(mil.statements().iter().cloned());
    }
    Ok(crate::mil::Mil::new(statements))
}

/// Debug dump (`--ast`, Step 9 of plan.md): the parsed MUL AST in Rust
/// `Debug` form, followed by the compiled MIL as text. Parses with the
/// prelude loaded, like the compile jobs, and shares one `let` scope
/// across the sources.
fn dump_ast(sources: &[(String, String)]) -> Result<Vec<u8>, String> {
    let texts: Vec<(&str, &str)> = sources
        .iter()
        .map(|(name, text)| (name.as_str(), text.as_str()))
        .collect();
    let mul = crate::mul::parser::parse_with_prelude_multi(&texts)?;
    let mil = crate::mil::Mil::new(crate::mul_mil::compile(&mul));
    Ok(format!("AST:\n{mul:#?}\nMIL:\n{}", crate::mil::emit::emit(&mil)).into_bytes())
}

/// Validate input bytes as UTF-8 text.
fn as_text(input: &[u8]) -> Result<&str, String> {
    std::str::from_utf8(input).map_err(|e| format!("input is not valid UTF-8: {e}"))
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
        assert_eq!(plan.inputs, vec![Some("song.mul".into())]);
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
        assert_eq!(plan.inputs, vec![None]);
        assert_eq!(plan.job, Job::MulToMidi);
        assert_eq!(plan.output, Output::Stdout);
    }

    #[test]
    fn stdin_dash_is_stdin() {
        let plan = plan(&parse(&["mlc", "-"])).unwrap();
        assert_eq!(plan.inputs, vec![None]);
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

    // -- Soundfont extraction (roadmap.md) ------------------------------------

    #[test]
    fn from_soundfont_extracts_soundfont_to_mul() {
        let plan = plan(&parse(&["mlc", "--from-soundfont", "font.sf2"])).unwrap();
        assert_eq!(plan.job, Job::SoundfontToMul);
        // The default output appends the MUL extension, like every job.
        assert_eq!(plan.output, Output::File("font.sf2.mul".into()));
    }

    #[test]
    fn from_soundfont_is_exclusive_with_the_other_format_switches() {
        let with_mil = parse(&["mlc", "--from-soundfont", "--from-mil", "font.sf2"]);
        assert!(plan(&with_mil).is_err());
        let with_to_mil = parse(&["mlc", "--from-soundfont", "--to-mil", "font.sf2"]);
        assert!(plan(&with_to_mil).is_err());
        // The AST dump needs MUL text; a soundfont is binary.
        let with_ast = parse(&["mlc", "--from-soundfont", "--ast", "font.sf2"]);
        assert!(plan(&with_ast).is_err());
    }

    #[test]
    fn from_soundfont_takes_one_input() {
        // A soundfont is a single binary file: several are an error ...
        let many = parse(&["mlc", "--from-soundfont", "a.sf2", "b.sf2"]);
        let err = plan(&many).unwrap_err();
        assert!(err.contains("exactly one"), "{err}");
        // ... while stdin (no input, or `-`) is fine and goes to stdout.
        let bare = plan(&parse(&["mlc", "--from-soundfont"])).unwrap();
        assert_eq!(bare.inputs, vec![None]);
        assert_eq!(bare.output, Output::Stdout);
        let dash = plan(&parse(&["mlc", "--from-soundfont", "-"])).unwrap();
        assert_eq!(dash.inputs, vec![None]);
        assert_eq!(dash.output, Output::Stdout);
    }

    // -- Multi-file processing (roadmap.md) -----------------------------------

    #[test]
    fn multiple_inputs_are_kept_in_order() {
        let plan = plan(&parse(&["mlc", "a.mul", "b.mul", "-o", "out.mid"])).unwrap();
        assert_eq!(
            plan.inputs,
            vec![Some("a.mul".into()), Some("b.mul".into())]
        );
        assert_eq!(plan.job, Job::MulToMidi);
        assert_eq!(plan.output, Output::File("out.mid".into()));
    }

    #[test]
    fn multiple_inputs_require_an_output() {
        // Several files compile as one program, but there is no single
        // input name to append the output extension to.
        let args = parse(&["mlc", "a.mul", "b.mul"]);
        let err = plan(&args).unwrap_err();
        assert!(err.contains("-o"), "{err}");
        // With `-o -` (stdout) it is fine.
        let plan = plan(&parse(&["mlc", "a.mul", "b.mul", "-o", "-"])).unwrap();
        assert_eq!(plan.output, Output::Stdout);
    }

    #[test]
    fn a_single_file_keeps_its_default_output() {
        // Only several files lose the default; one file keeps appending.
        let plan = plan(&parse(&["mlc", "a.mul"])).unwrap();
        assert_eq!(plan.output, Output::File("a.mul.mid".into()));
    }

    #[test]
    fn stdin_cannot_be_mixed_with_input_files() {
        // stdin is a single stream: `-` alongside (or before) files is an
        // error, while `-` alone stays stdin.
        assert!(plan(&parse(&["mlc", "-", "a.mul"])).is_err());
        assert!(plan(&parse(&["mlc", "a.mul", "-"])).is_err());
        assert!(plan(&parse(&["mlc", "a.mul", "-", "b.mul"])).is_err());
        let plan = plan(&parse(&["mlc", "-"])).unwrap();
        assert_eq!(plan.inputs, vec![None]);
    }
}
