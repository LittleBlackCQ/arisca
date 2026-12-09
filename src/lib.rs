macro_rules! debug_step {
    (@mark step) => { "~" };
    (@mark probe) => { "?" };
    (@mark progress) => { "*" };
    (@mark event) => { ">" };
    (@mark fallback) => { "!" };
    ($scope:expr; $kind:ident; $label:expr, $value:expr; $($detail:tt)+) => {
        log::debug!(
            "{:<12} {:<20} {:>14} | {}",
            format!("[{}]", $scope),
            format!("[{}] {}:", debug_step!(@mark $kind), $label),
            $value,
            format_args!($($detail)+),
        )
    };
    ($scope:expr; $kind:ident; $message:expr; $($detail:tt)+) => {
        log::debug!(
            "{:<12} {:<35} | {}",
            format!("[{}]", $scope),
            format!("[{}] {}", debug_step!(@mark $kind), $message),
            format_args!($($detail)+),
        )
    };
    ($scope:expr; $kind:ident; $message:expr $(,)?) => {
        log::debug!(
            "{:<12} {:<35} |",
            format!("[{}]", $scope),
            format!("[{}] {}", debug_step!(@mark $kind), $message),
        )
    };
}

pub mod aiger;
pub mod bipoly;
pub mod circuit;
pub mod config;
pub mod json;
pub mod portfolio;
pub mod verifier;

use std::error::Error;
use std::time::Instant;
pub type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync + 'static>>;

use aiger::AigerParser;
use bipoly::Polynomial;
use circuit::{AdderExtractor, Circuit, GenericExtractor, MajExtractor, Xor3Extractor, XorExtractor};
use config::{Config, ExtractMode, ReductionMode};
use portfolio::portfolio_main;
use verifier::verify;

pub fn apply_extractions(mut circuit: Circuit, modes: &[ExtractMode]) -> Circuit {
    for mode in modes {
        circuit = match mode {
            ExtractMode::Adder => AdderExtractor::run(&circuit),
            ExtractMode::Xor => GenericExtractor::run(&circuit, XorExtractor),
            ExtractMode::Maj => GenericExtractor::run(&circuit, MajExtractor),
            ExtractMode::Xor3 => GenericExtractor::run(&circuit, Xor3Extractor),
        };
    }
    circuit
}

pub fn run(cfg: Config) -> Result<Polynomial> {
    let start_time = Instant::now();
    let circuit = apply_extractions(AigerParser::from_aig(&cfg.path)?, &cfg.extract);

    let state = if cfg.portfolio || cfg.portfolio_config.is_some() {
        portfolio_main(circuit, cfg)?
    } else {
        let size_limit = matches!(cfg.mode, ReductionMode::Beam).then_some(cfg.size_limit);
        verify(&circuit, &cfg, size_limit)?
    };
    log::info!(
        "Execution Summary:\n    - {:.<25} {}\n    - {:.<25} {:?}",
        "Max Poly Size",
        state.poly_sizes.iter().copied().max().unwrap_or_default(),
        "Total Time",
        start_time.elapsed(),
    );
    Ok(state.poly)
}
