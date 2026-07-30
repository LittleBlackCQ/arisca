use crate::config::{ConeExpansion, Config, ReductionConfig};
use crate::{
    Result,
    bipoly::Polynomial,
    circuit::Circuit,
    verifier::{ReductionStats, verify},
};
use clap::Parser;
use log::{error, info};
use std::{
    collections::BTreeMap,
    sync::{Arc, mpsc},
    thread::spawn,
};

const PORTFOLIO_CONFIG: &str = include_str!("portfolio.toml");

type WorkerMap = BTreeMap<String, String>;
type PortfolioProfiles = BTreeMap<String, WorkerMap>;

#[derive(Parser, Debug, Clone)]
struct WorkerArgs {
    #[arg(long, default_value_t = false)]
    flip: bool,

    #[arg(long, default_value_t = false)]
    delay: bool,

    #[arg(long, value_enum)]
    cone_expansion: Option<ConeExpansion>,

    #[command(subcommand)]
    reduction: ReductionConfig,
}

pub struct Portfolio {
    configs: Vec<(String, Config)>,
}

impl Portfolio {
    pub fn new(cfg: Config) -> Result<Self> {
        let profiles = load_profiles()?;
        let profile = match &cfg.reduction {
            ReductionConfig::Portfolio(portfolio) => portfolio.profile.as_str(),
            _ => return Err("Portfolio::new called without portfolio reduction mode".into()),
        };
        let workers = profiles
            .get(profile)
            .ok_or_else(|| format!("Portfolio profile {:?} not found.", profile))?;

        let mut configs = Vec::new();
        for (worker_name, args) in workers {
            info!("{} with args: {:?}", worker_name, args);
            let worker_args = parse_worker_args(args)
                .map_err(|err| format!("Failed to parse worker {:?}: {err}", worker_name))?;

            let mut worker_cfg = cfg.clone();
            worker_cfg.flip = worker_args.flip;
            worker_cfg.delay = worker_args.delay;
            if let Some(cone_expansion) = worker_args.cone_expansion {
                worker_cfg.cone_expansion = cone_expansion;
            }
            worker_cfg.reduction = worker_args.reduction;
            configs.push((worker_name.clone(), worker_cfg));
        }

        Ok(Self { configs })
    }

    pub fn run(self, circuit: Arc<Circuit>) -> Result<(Polynomial, ReductionStats, String)> {
        let total_workers = self.configs.len();
        if total_workers == 0 {
            return Err("No portfolio configurations available.".into());
        }

        let (tx, rx) = mpsc::channel();

        for (worker_name, cfg) in self.configs {
            let tx_clone = tx.clone();
            let circuit_clone = Arc::clone(&circuit);

            spawn(move || {
                let mut local_stats = ReductionStats::new();
                let result = verify(&circuit_clone, &cfg, &mut local_stats, Some(cfg.size_limit));
                let _ = tx_clone.send((result, local_stats, worker_name));
            });
        }

        drop(tx);
        let mut completed = 0;

        while let Ok((result, local_stats, worker_name)) = rx.recv() {
            completed += 1;

            match result {
                Ok(poly) => {
                    return Ok((poly, local_stats, worker_name));
                }
                Err(e) => {
                    info!("{} failed: {:?}", worker_name, e);
                    if completed == total_workers {
                        return Err("All portfolio workers failed.".into());
                    }
                }
            }
        }

        Err("Portfolio aborted unexpectedly.".into())
    }
}

fn load_profiles() -> Result<PortfolioProfiles> {
    Ok(toml::from_str(PORTFOLIO_CONFIG)?)
}

fn parse_worker_args(args: &str) -> Result<WorkerArgs> {
    let mut argv = vec!["portfolio-worker".to_string()];
    argv.extend(args.split_whitespace().map(str::to_string));
    Ok(WorkerArgs::try_parse_from(argv)?)
}

pub fn portfolio_main(
    circuit: Circuit,
    cfg: Config,
    stats: &mut ReductionStats,
) -> Result<Polynomial> {
    info!("Starting portfolio...");
    let shared_circuit = Arc::new(circuit);
    let portfolio = Portfolio::new(cfg)?;
    match portfolio.run(shared_circuit) {
        Ok((poly, new_stats, name)) => {
            info!("{} finished first.", name);
            *stats = new_stats;
            Ok(poly)
        }
        Err(e) => {
            error!("Portfolio failed: {:?}", e);
            Err(e)
        }
    }
}
