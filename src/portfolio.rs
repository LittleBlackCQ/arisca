use crate::config::Config;
use crate::{
    Result,
    circuit::Circuit,
    json::ToJson,
    verifier::{ReductionState, meta::ReductionMeta, verify_with_cancel},
};
use clap::{CommandFactory, FromArgMatches, parser::ValueSource};

use log::info;
use serde::Deserialize;
use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::spawn,
};

pub struct Portfolio {
    configs: Vec<(String, Config)>,
}

#[derive(Deserialize)]
struct PortfolioConfig {
    workers: Vec<String>,
}

impl Portfolio {
    pub fn new(cfg: Config) -> Result<Self> {
        let workers: PortfolioConfig = match &cfg.portfolio_config {
            Some(path) => toml::from_str(&fs::read_to_string(path)?)?,
            None => toml::from_str(include_str!("../portfolio.toml"))?,
        };
        let command = Config::command_for_update();
        let configs = workers
            .workers
            .into_iter()
            .enumerate()
            .map(|(id, args)| {
                let words = std::iter::once("worker").chain(args.split_whitespace());
                let mut matches = command.clone().try_get_matches_from(words)?;

                // Only explicit worker arguments should override the base configuration.
                let implicit: Vec<_> = matches
                    .ids()
                    .filter(|id| {
                        matches.value_source(id.as_str()) != Some(ValueSource::CommandLine)
                    })
                    .cloned()
                    .collect();
                for id in implicit {
                    matches.try_clear_id(id.as_str())?;
                }

                let mut worker = cfg.clone();

                worker.flip = false;
                worker.sat = false;
                worker.delay = false;
                worker.update_from_arg_matches_mut(&mut matches)?;
                if worker.path != cfg.path
                    || worker.spec_str != cfg.spec_str
                    || worker.modulus != cfg.modulus
                    || worker.signed != cfg.signed
                    || worker.extract != cfg.extract
                {
                    return Err(
                        "portfolio workers cannot change path, spec, mod, signed, or extract"
                            .into(),
                    );
                }
                worker.portfolio = false;
                worker.portfolio_config = None;
                let name = format!("Worker{id}");
                info!("{}: {}", name, args);
                Ok((name, worker))
            })
            .collect::<Result<_>>()?;
        Ok(Self { configs })
    }

    pub fn run(self, circuit: Arc<Circuit>) -> Result<(ReductionState, String)> {
        let total_workers = self.configs.len();
        if total_workers == 0 {
            return Err("No portfolio configurations available.".into());
        }

        let (tx, rx) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut handles = Vec::with_capacity(total_workers);

        for (worker_name, cfg) in self.configs {
            let tx_clone = tx.clone();
            let circuit_clone = Arc::clone(&circuit);
            let cancelled_clone = Arc::clone(&cancelled);

            handles.push(spawn(move || {
                let result = verify_with_cancel(
                    &circuit_clone,
                    &cfg,
                    Some(cfg.size_limit),
                    Some(&cancelled_clone),
                );
                let _ = tx_clone.send((result, worker_name, cfg.meta_file));
            }));
        }

        drop(tx);
        let mut completed = 0;

        let outcome: Result<_> = loop {
            let Ok((result, worker_name, meta_file)) = rx.recv() else {
                break Err("Portfolio aborted unexpectedly.".into());
            };
            completed += 1;

            match result {
                Ok(state) => {
                    break Ok((state, worker_name, meta_file));
                }
                Err(e) => {
                    info!("{} failed: {:?}", worker_name, e);
                    if completed == total_workers {
                        break Err("All portfolio workers failed.".into());
                    }
                }
            }
        };

        cancelled.store(true, Ordering::Relaxed);
        for handle in handles {
            let _ = handle.join();
        }
        let (state, worker_name, meta_file) = outcome?;
        if let Some(path) = meta_file {
            ReductionMeta::new(&state.global_seq, &state.poly_sizes).write_json(path)?;
        }
        Ok((state, worker_name))
    }
}

pub fn portfolio_main(circuit: Circuit, cfg: Config) -> Result<ReductionState> {
    info!("Starting portfolio...");
    let shared_circuit = Arc::new(circuit);
    let portfolio = Portfolio::new(cfg)?;
    match portfolio.run(shared_circuit) {
        Ok((state, name)) => {
            info!("{} finished first.", name);
            Ok(state)
        }
        Err(e) => Err(e),
    }
}
