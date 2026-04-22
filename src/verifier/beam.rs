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

struct ProbedCandidate {
    ratio: f64,
    state: ReductionState,
}

enum SearchStep {
    Trivial(ReductionState),
    Terminal(ReductionState),
    Hard(usize, Vec<ProbedCandidate>),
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
        let mut frontier = match self.compress_to_decision(ctx, init_state, size_limit)? {
            SearchStep::Terminal(state) => return Ok(state),
            SearchStep::Hard(_, candidates) => vec![candidates],
            SearchStep::Trivial(_) => unreachable!("compress_to_decision should not return Trivial"),
        };

        loop {
            let mut rollout_results: Vec<(usize, Vec<ProbedCandidate>)> = Vec::new();

            for (beam_idx, candidates) in frontier.into_iter().enumerate() {
                let expansions = self.take_top_expansions(candidates, self.expansion_width);
                for (expansion_idx, candidate) in expansions.into_iter().enumerate() {
                    debug!(
                        "{:<12} {:<20} {:>14} | Source size: {}",
                        "[BEAM]",
                        "[>] Rollout:",
                        format!("b = {} / e = {}", beam_idx, expansion_idx),
                        candidate.state.poly.size()
                    );
                    match self.rollout(ctx, candidate.state, size_limit)? {
                    SearchStep::Terminal(state) => return Ok(state),
                    SearchStep::Hard(source_size, candidates) => rollout_results.push((source_size, candidates)),
                    SearchStep::Trivial(_) => unreachable!("rollout should end at a decision point"),
                }
                }
            }

            if rollout_results.is_empty() {
                return Err("Beam search produced no frontier".into());
            }

            rollout_results.sort_by_key(|(source_size, _)| *source_size);
            rollout_results.truncate(self.frontier_width);

            if let Some(stats) = stats.as_deref_mut() {
                for (source_size, _) in &rollout_results {
                    stats.update_size(*source_size);
                }
            }

            debug!(
                "{:<12} {:<20} {:>14} | Beam sizes: {:?}",
                "[MAIN]",
                "[*] Beam:",
                format!("{}/{}", rollout_results.len(), self.frontier_width),
                rollout_results
                    .iter()
                    .map(|(source_size, _)| *source_size)
                    .collect::<Vec<_>>()
            );

            if rollout_results.is_empty() {
                return Err("Beam search produced no expandable frontier".into());
            }

            frontier = rollout_results
                .into_iter()
                .map(|(_, candidates)| candidates)
                .collect();
        }
    }

    fn rollout(
        &self,
        ctx: &ReductionContext,
        mut state: ReductionState,
        size_limit: Option<usize>,
    ) -> Result<SearchStep> {
        for _ in 0..self.rollout_steps {
            match self.compress_to_decision(ctx, state, size_limit)? {
                SearchStep::Terminal(state) => return Ok(SearchStep::Terminal(state)),
                SearchStep::Hard(_, candidates) => {
                    let mut candidates = self.take_top_expansions(candidates, 1);
                    if candidates.is_empty() {
                        return Err("Hard state has no expandable candidates".into());
                    }
                    state = candidates.remove(0).state;
                }
                SearchStep::Trivial(_) => unreachable!("compress_to_decision should not return Trivial"),
            }
        }
        self.compress_to_decision(ctx, state, size_limit)
    }

    fn compress_to_decision(
        &self,
        ctx: &ReductionContext,
        mut state: ReductionState,
        size_limit: Option<usize>,
    ) -> Result<SearchStep> {
        loop {
            match self.probe_candidates(ctx, &state, size_limit)? {
                SearchStep::Trivial(next_state) => {
                    state = next_state;
                    continue;
                }
                SearchStep::Hard(source_size, candidates) => {
                    debug!(
                        "{:<12} {:<20} {:>14} | Current size: {}",
                        "[BEAM]",
                        "[>] Hard state:",
                        "-",
                        source_size
                    );
                    return Ok(SearchStep::Hard(source_size, candidates))
                }
                SearchStep::Terminal(state) => return Ok(SearchStep::Terminal(state)),
            }
        }
    }

    fn probe_candidates(
        &self,
        ctx: &ReductionContext,
        state: &ReductionState,
        size_limit: Option<usize>,
    ) -> Result<SearchStep> {
        if state.var_domain.candidates().is_empty() {
            return Ok(SearchStep::Terminal(state.clone()));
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

        let mut non_trivial = Vec::new();

        for (var, _) in stats {
            let mut engine = ReductionEngine::new("BEAM", ctx, state.clone(), None, size_limit);
            if let Err(err) = engine.reduce_var(var, Some(&guard)) {
                debug!("Var: {:?} failed. Error: {:?}", var, err);
                continue;
            }

            let ratio =
                (engine.state.poly.size() as f64 - current_size as f64) / current_size as f64;
            debug!(
                "{:<12} {:<20} {:>14} | Ratio: {:.3}",
                format!("[{}]", engine.name),
                "[?] Probing size:",
                format!("{}", engine.state.poly.size()),
                ratio
            );
            let next_state = engine.state;
            if next_state.var_domain.candidates().is_empty() {
                return Ok(SearchStep::Terminal(next_state));
            }

            if ratio < self.max_ratio {
                debug!(
                    "{:<12} {:<20} {:>14} | Ratio: {:.3}",
                    format!("[{}]", "BEAM"),
                    "[*] Chosen:",
                    format!("{}", next_state.poly.size()),
                    ratio
                );
                return Ok(SearchStep::Trivial(next_state));
            }

            non_trivial.push(ProbedCandidate {
                ratio,
                state: next_state,
            });
        }

        Ok(SearchStep::Hard(state.poly.size(), non_trivial))
    }

    fn take_top_expansions(
        &self,
        mut candidates: Vec<ProbedCandidate>,
        limit: usize,
    ) -> Vec<ProbedCandidate> {
        candidates.sort_by(|lhs, rhs| lhs.ratio.total_cmp(&rhs.ratio));
        candidates.truncate(limit);
        candidates
    }
}
