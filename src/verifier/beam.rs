use super::{
    ReductionContext, ReductionEngine, ReductionState, ReductionStats, SizeGuard,
    build_occurrence_stats,
};
use crate::Result;
use crate::config::BeamConfig;
use crate::verifier::topo::VarDomain;

use log::debug;

pub struct BeamSearch {
    no_size_sort: bool,
    max_ratio: f64,
    abort_ratio: usize,
    expansion_width: usize,
    frontier_width: usize,
    rollout_steps: usize,
}

impl BeamSearch {
    pub fn new(config: BeamConfig) -> Self {
        Self {
            no_size_sort: config.search.no_size_sort,
            max_ratio: config.search.max_ratio,
            abort_ratio: config.search.abort_ratio,
            expansion_width: config.expansion_width,
            frontier_width: config.frontier_width,
            rollout_steps: config.rollout_steps,
        }
    }

    pub fn run(
        &self,
        ctx: &ReductionContext,
        init_state: ReductionState,
        mut stats: Option<&mut ReductionStats>,
        size_limit: Option<usize>,
    ) -> Result<ReductionState> {
        let mut frontier = vec![init_state];

        loop {
            let mut rollout_results = Vec::new();

            if frontier.len() == 1 && frontier[0].global_seq.is_empty() {
                let initial = frontier.pop().expect("frontier unexpectedly empty");
                let samples =
                    self.sample_expansions(ctx, initial, self.expansion_width * self.frontier_width, size_limit)?;
                self.collect_rollouts(ctx, samples, &mut rollout_results, size_limit)?;
            } else {
                for state in frontier.into_iter() {
                    if state.var_domain.candidates().is_empty() {
                        return Ok(state);
                    }
                    let samples = self.sample_expansions(ctx, state, self.expansion_width, size_limit)?;
                    self.collect_rollouts(ctx, samples, &mut rollout_results, size_limit)?;
                }
            }

            if rollout_results.is_empty() {
                return Err("Beam search produced no frontier".into());
            }

            rollout_results.sort_by_key(|state| state.poly.size());
            rollout_results.truncate(self.frontier_width);

            if let Some(stats) = stats.as_deref_mut() {
                for state in &rollout_results {
                    stats.update_size(state.poly.size());
                }
            }

            let all_terminal = rollout_results
                .iter()
                .all(|state| state.var_domain.candidates().is_empty());
            if all_terminal {
                return Ok(rollout_results.remove(0));
            }

            debug!(
                "{:<12} {:<20} {:>14} | Beam sizes: {:?}",
                "[MAIN]",
                "[*] Beam:",
                format!("{}/{}", rollout_results.len(), self.frontier_width),
                rollout_results
                    .iter()
                    .map(|state| state.poly.size())
                    .collect::<Vec<_>>()
            );

            frontier = rollout_results;
        }
    }

    fn sample_expansions(
        &self,
        ctx: &ReductionContext,
        state: ReductionState,
        sample_limit: usize,
        size_limit: Option<usize>,
    ) -> Result<Vec<ReductionState>> {
        if sample_limit == 0 {
            return Ok(Vec::new());
        }
        let current_size = state.poly.size();
        let guard = SizeGuard::new(self.abort_ratio * current_size);
        let mut stats = build_occurrence_stats(state.var_domain.candidates(), &state.poly);
        stats.sort_by_key(|(v, count)| {
            if self.no_size_sort {
                *count
            } else {
                let sub_size = ctx.substitutions.get(v).map(|s| s.size()).unwrap_or(0) as u32;
                count * sub_size
            }
        });
        let candidates: Vec<_> = stats.into_iter().map(|(v, _)| v).collect();

        let mut acceptable = Vec::new();
        let mut fallback = Vec::new();

        for var in candidates {
            let mut engine = ReductionEngine::new("BEAM", ctx, state.clone(), None, size_limit);
            if let Err(err) = engine.reduce_var(var, Some(&guard)) {
                debug!("Var: {:?} failed. Error: {:?}", var, err);
                continue;
            }

            let next_state = engine.state;
            let new_size = next_state.poly.size();
            let ratio = (new_size as f64 - current_size as f64) / current_size as f64;

            if ratio < self.max_ratio {
                acceptable.push(next_state);
                if acceptable.len() >= sample_limit {
                    break;
                }
            } else {
                fallback.push((ratio, next_state));
            }
        }

        if acceptable.len() >= sample_limit {
            return Ok(acceptable);
        }

        fallback.sort_by(|(lhs_ratio, lhs_state), (rhs_ratio, rhs_state)| {
            lhs_ratio
                .total_cmp(rhs_ratio)
                .then_with(|| lhs_state.poly.size().cmp(&rhs_state.poly.size()))
        });

        for (_, state) in fallback
            .into_iter()
            .take(sample_limit.saturating_sub(acceptable.len()))
        {
            acceptable.push(state);
        }

        Ok(acceptable)
    }

    fn collect_rollouts(
        &self,
        ctx: &ReductionContext,
        samples: Vec<ReductionState>,
        rollout_results: &mut Vec<ReductionState>,
        size_limit: Option<usize>,
    ) -> Result<()> {
        for sample in samples {
            let rolled = self.rollout(ctx, sample, size_limit)?;
            rollout_results.push(rolled);
        }
        Ok(())
    }

    fn rollout(
        &self,
        ctx: &ReductionContext,
        mut state: ReductionState,
        size_limit: Option<usize>,
    ) -> Result<ReductionState> {
        for _ in 1..self.rollout_steps {
            if state.var_domain.candidates().is_empty() {
                break;
            }
            let mut sampled = self.sample_expansions(ctx, state.clone(), 1, size_limit)?;
            if sampled.is_empty() {
                break;
            }
            state = sampled.remove(0);
        }
        Ok(state)
    }
}
