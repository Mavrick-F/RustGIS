//! `rustgis-server`: see [`rustgis_server`].

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match rustgis_server::run(&args) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("rustgis-server: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
