use std::process::ExitCode;

use arisca::config::{Config, init_logger};
use log::info;

fn main() -> ExitCode {
    let cfg = Config::parse_args();
    let result = init_logger(cfg.log_file.as_ref()).and_then(|()| {
        info!("Verifying circuit file {:?}", cfg.path);
        arisca::run(cfg)
    });

    match result {
        Ok(poly) if poly.is_zero() => {
            info!("Verification success!");
            ExitCode::SUCCESS
        }
        Ok(poly) => {
            info!("Verification failed! Residue polynomial: {poly:?}.");
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!("Error: {err}");
            ExitCode::from(2)
        }
    }
}
