use clap::{Args, Parser, ValueEnum};
use env_logger::{Builder, Env, Target};
use rug::Integer;
use std::fs::File;
use std::path::PathBuf;

#[derive(Clone, Debug, ValueEnum)]
pub enum ReductionMode {
    DFS,
    BFS,
    Random,
    Heuristic,
    Beam,
}

#[derive(Args, Clone, Debug)]
pub struct BeamConfig {
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u32).range(1..), help = "Expansions sampled from each beam state")]
    pub expansion_width: u32,

    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u32).range(1..), help = "Beam states retained after each iteration")]
    pub frontier_width: u32,

    #[arg(
        long,
        default_value_t = 2,
        help = "Greedy rollout steps per sampled expansion"
    )]
    pub rollout_steps: usize,

    #[arg(
        long,
        default_value_t = 2.0,
        help = "Annealing strength; 1 disables annealing"
    )]
    pub anneal_base: f64,
}

#[derive(Clone, Debug, Eq, PartialEq, ValueEnum)]
pub enum ExtractMode {
    Adder,
    Xor,
    Maj,
    Xor3,
}

#[derive(Clone, Parser, Debug)]
#[command(version, about, long_about = None, args_override_self = true)]
pub struct Config {
    #[arg(value_name = "AIG_FILE")]
    pub path: PathBuf,

    #[arg(short, long)]
    pub log_file: Option<PathBuf>,

    #[arg(long)]
    pub meta_file: Option<PathBuf>,

    #[arg(short = 's', long = "spec", value_name = "INPUT_SPEC")]
    pub spec_str: Option<String>,

    #[arg(long = "mod", value_parser = parse_modulus)]
    pub modulus: Option<Integer>,

    #[arg(long, help = "Whether the input spec is signed")]
    pub signed: bool,

    #[arg(
        long,
        default_value_t = 0.01,
        help = "Maximum size ratio between the reduced polynomial size and the original size"
    )]
    pub max_ratio: f64,

    #[arg(
        long,
        default_value_t = 1000000,
        help = "Polynomial size limit for beam search and portfolio workers"
    )]
    pub size_limit: usize,

    #[arg(long, default_value_t = false, help = "Enable dual variables")]
    pub flip: bool,

    #[arg(
        long,
        conflicts_with = "flip",
        help = "Dynamically learn simplification rules with SAT"
    )]
    pub sat: bool,

    #[arg(
        long,
        default_value_t = false,
        help = "Whether to delay the reduction of cone polynomial during the main reduction"
    )]
    pub delay: bool,

    #[arg(long, default_value_t = false, help = "Enable portfolio mode")]
    pub portfolio: bool,

    #[arg(long, value_name = "TOML_FILE", help = "Portfolio configuration")]
    pub portfolio_config: Option<PathBuf>,

    #[arg(short, long, value_enum, default_value_t = ReductionMode::Heuristic, help = "Reduction mode")]
    pub mode: ReductionMode,

    #[command(flatten)]
    pub beam: BeamConfig,

    #[arg(short = 'e', long = "extract", value_enum, use_value_delimiter = true, default_values_t = vec![ExtractMode::Adder, ExtractMode::Xor3, ExtractMode::Maj, ExtractMode::Xor], help = "Apply extraction strategy (single) or strategies in sequence (e.g., -e xor,adder,xor3). Default: adder,xor3,maj,xor")]
    pub extract: Vec<ExtractMode>,
}

impl Config {
    pub fn parse_args() -> Self {
        Self::parse()
    }
}


fn parse_modulus(value: &str) -> Result<Integer, &'static str> {
    match value.parse::<Integer>() {
        Ok(modulus) if modulus > 0 => Ok(modulus),
        _ => Err("modulus must be a positive integer"),
    }
}

pub fn init_logger(log_file: Option<&PathBuf>) -> crate::Result<()> {
    let mut builder = Builder::from_env(Env::default().default_filter_or("info"));

    builder.format_timestamp(None).format_target(false);

    if let Some(log_path) = log_file {
        let file = File::create(log_path)
            .map_err(|err| format!("Cannot create log file '{}': {err}", log_path.display()))?;
        builder.target(Target::Pipe(Box::new(file)));
    } else {
        builder.target(Target::Stdout);
    }

    builder.try_init()?;
    Ok(())
}
