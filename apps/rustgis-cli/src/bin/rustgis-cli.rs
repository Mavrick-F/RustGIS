//! The `rustgis-cli` program: the command line in this package's library, on the program's
//! arguments.

fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(rustgis_cli::main_with(std::env::args().skip(1).collect()))
}
