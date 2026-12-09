use crate::config::Config;
use crate::{
    Result,
    circuit::Circuit,
    json::ToJson,
    verifier::{ReductionState, meta::ReductionMeta, verify_with_cancel},
};
use clap::{Parser, ValueEnum};

use log::info;
use serde::Deserialize;
use std::{
    fs,
    path::Path,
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

fn value_name(value: &impl ValueEnum) -> String {
    value.to_possible_value().unwrap().get_name().to_owned()
}

fn base_args(cfg: &Config) -> Vec<String> {
    let mut args = vec![
        "worker".into(),
        cfg.path.to_string_lossy().into_owned(),
        format!("--max-ratio={}", cfg.max_ratio),
        format!("--size-limit={}", cfg.size_limit),
        format!("--mode={}", value_name(&cfg.mode)),
        format!("--expansion-width={}", cfg.beam.expansion_width),
        format!("--frontier-width={}", cfg.beam.frontier_width),
        format!("--rollout-steps={}", cfg.beam.rollout_steps),
        format!("--anneal-base={}", cfg.beam.anneal_base),
        format!(
            "--extract={}",
            cfg.extract
                .iter()
                .map(value_name)
                .collect::<Vec<_>>()
                .join(",")
        ),
    ];
    args.extend(
        [
            cfg.log_file
                .as_ref()
                .map(|path| format!("--log-file={}", path.to_string_lossy())),
            cfg.meta_file
                .as_ref()
                .map(|path| format!("--meta-file={}", path.to_string_lossy())),
            cfg.spec_str.as_ref().map(|spec| format!("--spec={spec}")),
            cfg.modulus.as_ref().map(|modulus| format!("--mod={modulus}")),
            cfg.signed.then(|| "--signed".into()),
        ]
        .into_iter()
        .flatten(),
    );
    args
}

impl Portfolio {
    pub fn new(cfg: Config) -> Result<Self> {
        let path = cfg.portfolio_config.as_deref().unwrap_or(Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/portfolio.toml"
        )));
        let source = fs::read_to_string(path)?;
        let workers: PortfolioConfig = toml::from_str(&source)?;
        let base_args = base_args(&cfg);
        let configs = workers
            .workers
            .into_iter()
            .enumerate()
            .map(|(id, args)| {
                let words = args.split_whitespace().map(str::to_owned);
                let mut worker = Config::try_parse_from(base_args.iter().cloned().chain(words))?;
                if worker.path != cfg.path
                    || worker.spec_str != cfg.spec_str
                    || worker.modulus != cfg.modulus
                    || worker.signed != cfg.signed
                    || worker.extract != cfg.extract
                {
                    return Err(
                        "portfolio workers cannot change path, spec, mod, signed, or extract".into(),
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
