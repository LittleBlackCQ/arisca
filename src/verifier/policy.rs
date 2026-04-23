use super::{ReductionEngine, ReductionState, SizeGuard, Substitution, VarDomain, build_occurrence_stats};
use crate::config::SearchConfig;
use crate::{
    Result,
    bipoly::{Polynomial, VarId},
};

use log::debug;
use rand::{seq::SliceRandom, thread_rng};
use std::collections::HashMap;

pub enum ReductionAction {
    Reduce(VarId),
    Replace(ReductionState),
    Skip,
    Stop,
}

pub trait ReductionPolicy {
    fn next_action(&mut self, _engine: &mut ReductionEngine) -> Result<ReductionAction>;
}

pub struct DefaultPolicy;
impl ReductionPolicy for DefaultPolicy {
    fn next_action(&mut self, engine: &mut ReductionEngine) -> Result<ReductionAction> {
        if let Some(var) = engine.state.var_domain.candidates().last() {
            Ok(ReductionAction::Reduce(*var))
        } else {
            Ok(ReductionAction::Stop)
        }
    }
}

pub struct RandomPolicy;
impl ReductionPolicy for RandomPolicy {
    fn next_action(&mut self, engine: &mut ReductionEngine) -> Result<ReductionAction> {
        if let Some(v) = engine
            .state
            .var_domain
            .candidates()
            .choose(&mut thread_rng())
        {
            Ok(ReductionAction::Reduce(*v))
        } else {
            Ok(ReductionAction::Stop)
        }
    }
}

pub struct LazyGreedyPolicy {
    no_size_sort: bool,
    max_ratio: f64,
    abort_ratio: usize,
    penalty: HashMap<VarId, u32>,
}

impl ReductionPolicy for LazyGreedyPolicy {
    fn next_action(&mut self, engine: &mut ReductionEngine) -> Result<ReductionAction> {
        let candidates = engine.state.var_domain.candidates();
        if candidates.len() == 0 {
            return Ok(ReductionAction::Stop);
        } else if candidates.len() == 1 {
            return Ok(ReductionAction::Reduce(candidates[0]));
        }

        let candidates = self.sort_queue_by_occ_penalty(
            &candidates,
            &engine.state.poly,
            &engine.ctx.substitutions,
        );
        let origin_state = engine.state.clone();
        let current_size = engine.state.poly.size();
        let mut best_candidate: Option<(f64, VarId, ReductionState)> = None;

        let guard = SizeGuard::new(self.abort_ratio * current_size);
        for &var in &candidates {
            if let Err(err) = engine.reduce_var(var, Some(&guard)) {
                debug!("Var: {:?} failed. Error: {:?}", var, err);
                engine.state = origin_state.clone();
                continue;
            }
            let ratio = engine
                .state
                .poly_ratios
                .last()
                .copied()
                .unwrap_or_else(|| {
                    debug!(
                        "{:<12} {:<20} {:>14} | Missing ratio for var {}",
                        format!("[{}]", engine.name),
                        "[!] Ratio fallback:",
                        "-",
                        var
                    );
                    (engine.state.poly.size() as f64 - current_size as f64) / current_size as f64
                });
            debug!(
                "{:<12} {:<20} {:>14} | Ratio: {:.3}",
                format!("[{}]", engine.name),
                "[?] Probing size:",
                format!("{}", engine.state.poly.size()),
                ratio
            );
            if ratio < self.max_ratio {
                debug!(
                    "{:<12} {:<20} {:>14} | Action: Skip",
                    format!("[{}]", engine.name),
                    format!("[*] Chosen var:"),
                    var,
                );
                return Ok(ReductionAction::Skip);
            } else {
                let value = self.penalty.entry(var).or_insert(1);
                *value = value.saturating_mul(2);
                match best_candidate {
                    None => best_candidate = Some((ratio, var, engine.state.clone())),
                    Some((best_ratio, _, _)) => {
                        if ratio < best_ratio {
                            best_candidate = Some((ratio, var, engine.state.clone()));
                        }
                    }
                }
                engine.state = origin_state.clone();
            }
        }
        if let Some((_, var, state)) = best_candidate {
            debug!(
                "{:<12} {:<20} {:>14} | Action: Replace",
                format!("[{}]", engine.name),
                format!("[*] Chosen var:"),
                var,
            );
            return Ok(ReductionAction::Replace(state));
        } else {
            return Ok(ReductionAction::Reduce(candidates[0]));
        }
    }
}

impl LazyGreedyPolicy {
    pub fn new(config: SearchConfig) -> Self {
        LazyGreedyPolicy {
            no_size_sort: config.no_size_sort,
            max_ratio: config.max_ratio,
            abort_ratio: config.abort_ratio,
            penalty: HashMap::new(),
        }
    }

    fn sort_queue_by_occ_penalty(
        &mut self,
        candidates: &[VarId],
        poly: &Polynomial,
        substitutions: &HashMap<VarId, Substitution>,
    ) -> Vec<VarId> {
        let mut stats = build_occurrence_stats(candidates, poly);
        stats.sort_by_key(|(v, count)| {
            let count = if self.no_size_sort {
                *count
            } else {
                let sub_size = substitutions.get(v).map(|s| s.size()).unwrap_or(0) as u32;
                count * sub_size
            };
            // avoid overflow here
            count.saturating_mul(*self.penalty.entry(*v).or_insert(1))
        });
        stats.into_iter().map(|(v, _)| v).collect()
    }
}
