use clap::Parser;
use env_logger::{Builder, Env, Target};
use std::path::PathBuf;

use arisca::{
    aiger::{AigerParser, ToAig},
    apply_extractions,
    config::ExtractMode,
    json::ToJson,
};

#[derive(Parser)]
#[command(name = "extract")]
struct Config {
    #[arg(value_name = "AIG_FILE")]
    path: PathBuf,

    #[arg(
        short = 'e',
        long = "extract",
        value_enum,
        use_value_delimiter = true,
        help = "Apply extraction strategy (single) or strategies in sequence (e.g., -e xor,adder,xor3)"
    )]
    extract: Vec<ExtractMode>,

    #[arg(short, long, value_name = "DOT_FILE")]
    dot_file: Option<PathBuf>,

    #[arg(short = 'a', long = "aig", value_name = "OUTPUT_AIG")]
    aig_file: Option<PathBuf>,

    #[arg(short = 'j', long = "json", value_name = "OUTPUT_JSON")]
    json_file: Option<PathBuf>,
}

fn main() -> Result<(), String> {
    init_logger();
    let args = Config::parse();

    let circuit = apply_extractions(AigerParser::from_aig(args.path)?, &args.extract);

    if let Some(dot_file) = args.dot_file {
        circuit.to_dot(&dot_file, None);
        log::info!("DOT file written to: {:?}", dot_file);
    }

    if let Some(aig_output_path) = args.aig_file {
        circuit
            .write_aig(&aig_output_path)
            .map_err(|e| format!("Failed to write AIG file: {}", e))?;

        log::info!("AIG file written to: {:?}", aig_output_path);
    }

    if let Some(json_output_path) = args.json_file {
        circuit
            .write_json(&json_output_path)
            .map_err(|e| format!("Failed to write JSON file: {}", e))?;

        log::info!("JSON file written to: {:?}", json_output_path);
    }
    Ok(())
}

fn init_logger() {
    let mut builder = Builder::from_env(Env::default().default_filter_or("info"));
    builder.format_timestamp(None).format_target(false);
    builder.target(Target::Stdout);
    builder.init();
}
