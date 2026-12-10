mod cli;
mod mil;
mod mil_midi;
mod mul;
mod mul_mil;

fn main() -> std::process::ExitCode {
    cli::main()
}