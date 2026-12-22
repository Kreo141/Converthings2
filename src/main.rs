use clap::Parser;
use converthings::cancel::CancellationController;
use converthings::cli::{execute_cli, Cli};
use std::process::ExitCode;

fn main() -> ExitCode {
    CancellationController::install_signal_handler();

    let cli = Cli::parse();
    let code = execute_cli(cli);
    ExitCode::from(code.clamp(0, 255) as u8)
}
