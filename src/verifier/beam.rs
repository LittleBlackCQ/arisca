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
    beam_width: usize,
}

impl BeamSearch {
    pub fn new(config: BeamConfig) -> Self {
        Self {
            no_size_sort: config.search.no_size_sort,
            max_ratio: config.search.max_ratio,
            abort_ratio: config.search.abort_ratio,
            beam_width: config.beam_width,
        }
    }

    pub fn run(
        &self,
        ctx: &ReductionContext,
        init_state: ReductionState,
        mut stats: Option<&mut ReductionStats>,
        size_limit: Option<usize>,
    ) -> Result<ReductionState> {
        let mut beam = vec![init_state];

        loop {
            let mut completed = Vec::new();
            let mut next = Vec::new();

            for state in beam.into_iter() {
                let candidates = state.var_domain.candidates();
                if candidates.is_empty() {
                    completed.push(state);
                    continue;
                }

                let children = self.expand_frontier(ctx, state, size_limit)?;
                if children.is_empty() {
                    continue;
                }
                next.extend(children);
            }

            if next.is_empty() {
                if completed.is_empty() {
                    return Err("Beam search produced no frontier".into());
                }
                completed.sort_by_key(|state| state.poly.size());
                return Ok(completed.remove(0));
            }

            next.sort_by_key(|state| state.poly.size());
            next.truncate(self.beam_width);

            if let Some(stats) = stats.as_deref_mut() {
                for state in &next {
                    stats.update_size(state.poly.size());
                }
            }

            let all_terminal = next
                .iter()
                .all(|state| state.var_domain.candidates().is_empty());
            if all_terminal {
                return Ok(next.remove(0));
            }

            debug!(
                "{:<12} {:<20} {:>14} | Beam sizes: {:?}",
                "[MAIN]",
                "[*] Beam:",
                format!("{}/{}", next.len(), self.beam_width),
                next.iter().map(|state| state.poly.size()).collect::<Vec<_>>()
            );

            beam = next;
        }
    }

    fn expand_frontier(
        &self,
        ctx: &ReductionContext,
        state: ReductionState,
        size_limit: Option<usize>,
    ) -> Result<Vec<ReductionState>> {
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
                if acceptable.len() >= self.beam_width {
                    break;
                }
            } else {
                fallback.push((ratio, next_state));
            }
        }

        if acceptable.len() >= self.beam_width {
            return Ok(acceptable);
        }

        fallback.sort_by(|(lhs_ratio, lhs_state), (rhs_ratio, rhs_state)| {
            lhs_ratio
                .total_cmp(rhs_ratio)
                .then_with(|| lhs_state.poly.size().cmp(&rhs_state.poly.size()))
        });

        for (_, state) in fallback
            .into_iter()
            .take(self.beam_width.saturating_sub(acceptable.len()))
        {
            acceptable.push(state);
        }

        Ok(acceptable)
    }
}
