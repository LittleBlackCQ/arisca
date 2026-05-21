use super::{
    build_occurrence_stats, ReductionContext, ReductionEngine, ReductionState, ReductionStats,
    SizeGuard,
};
use crate::config::BeamConfig;
use crate::verifier::topo::VarDomain;
use crate::Result;

use log::debug;
use rand::{thread_rng, Rng};

pub struct BeamSearch {
    no_size_sort: bool,
    max_ratio: f64,
    expansion_width: usize,
    frontier_width: usize,
    rollout_steps: usize,
}

enum SearchStep {
    Trivial(ReductionState),
    Terminal(ReductionState),
    Hard(ReductionState, Vec<ReductionState>),
    Aborted,
}

impl BeamSearch {
    pub fn new(config: BeamConfig) -> Self {
        Self {
            no_size_sort: config.search.no_size_sort,
            max_ratio: config.search.max_ratio,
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
        if let Some(s) = stats.as_deref_mut() {
            s.update_size(init_state.poly.size());
        }
        let mut init_max = 0;
        let mut frontier = match self.compress_to_decision(ctx, init_state, size_limit, &mut init_max)? {
            SearchStep::Terminal(state) => return Ok(state),
            SearchStep::Hard(_, candidates) => vec![candidates],
            SearchStep::Aborted => return Err("Initial state exceeds size limit".into()),
            SearchStep::Trivial(_) => {
                unreachable!("compress_to_decision should not return Trivial")
            }
        };
        if let Some(s) = stats.as_deref_mut() {
            s.update_size(init_max);
        }

        loop {
            let mut rollout_results: Vec<(ReductionState, Vec<ReductionState>, usize)> = Vec::new();

            for (beam_idx, candidates) in frontier.into_iter().enumerate() {
                let pool_len = candidates.len();
                let expansions = self.take_top_expansions(candidates, self.expansion_width);
                debug!(
                    "{:<12} {:<20} {:>14} | Candidates: {} -> Sample {:?}",
                    "[BEAM]",
                    "[>] Expand pool:",
                    format!("b:{}", beam_idx),
                    pool_len,
                    expansions
                        .iter()
                        .map(|state| state.global_seq.last().copied().unwrap_or(-1))
                        .collect::<Vec<_>>()
                );
                for (expansion_idx, candidate) in expansions.into_iter().enumerate() {
                    debug!(
                        "{:<12} {:<20} {:>14} |",
                        "[BEAM]",
                        "[>] Rollout:",
                        format!("b:{} e:{}", beam_idx, expansion_idx),
                    );
                    let mut local_max = 0;
                    match self.rollout(ctx, candidate, size_limit, &mut local_max)? {
                        SearchStep::Terminal(state) => return Ok(state),
                        SearchStep::Hard(origin, candidates) => {
                            rollout_results.push((origin, candidates, local_max))
                        }
                        SearchStep::Aborted => {
                            debug!(
                                "{:<12} {:<20} {:>14} | Aborted",
                                "[BEAM]",
                                "[>] Rollout:",
                                format!("b:{} e:{}", beam_idx, expansion_idx),
                            );
                        }
                        SearchStep::Trivial(_) => {
                            unreachable!("rollout should end at a decision point")
                        }
                    }
                }
            }

            if rollout_results.is_empty() {
                return Err("Beam search produced no frontier".into());
            }

            rollout_results.sort_by_key(|(origin, _, _)| origin.poly.size());
            rollout_results.truncate(self.frontier_width);

            if let Some(s) = stats.as_deref_mut() {
                if let Some(&min_max) = rollout_results.iter().map(|(_, _, m)| m).min() {
                    s.update_size(min_max);
                }
            }

            debug!(
                "{:<12} {:<20} {:>14} | Beam states: {}",
                "[MAIN]",
                "[*] Beam:",
                format!("{}/{}", rollout_results.len(), self.frontier_width),
                rollout_results
                    .iter()
                    .map(|(origin, _, _)| {
                        format!(
                            "p:{}/{} s:{} v:{}",
                            origin.global_seq.len(),
                            origin.var_domain.len(),
                            origin.poly.size(),
                            origin.global_seq.last().copied().unwrap_or(-1),
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("; ")
            );

            if rollout_results.is_empty() {
                return Err("Beam search produced no expandable frontier".into());
            }

            frontier = rollout_results
                .into_iter()
                .map(|(_, candidates, _)| candidates)
                .collect();
        }
    }

    fn rollout(
        &self,
        ctx: &ReductionContext,
        mut state: ReductionState,
        size_limit: Option<usize>,
        local_max: &mut usize,
    ) -> Result<SearchStep> {
        for step in 0..self.rollout_steps {
            match self.compress_to_decision(ctx, state, size_limit, local_max)? {
                SearchStep::Terminal(state) => return Ok(SearchStep::Terminal(state)),
                SearchStep::Hard(_, candidates) => {
                    let pool_len = candidates.len();
                    let mut candidates = self.take_top_expansions(candidates, 1);
                    if candidates.is_empty() {
                        return Err("Hard state has no expandable candidates".into());
                    }
                    let picked = candidates.remove(0);
                    debug!(
                        "{:<12} {:<20} {:>14} | Candidates: {} -> Sample {}",
                        "[BEAM]",
                        "[>] Rollout pick:",
                        format!("{}/{}", step + 1, self.rollout_steps),
                        pool_len,
                        picked.global_seq.last().copied().unwrap_or(-1)
                    );
                    state = picked;
                }
                SearchStep::Trivial(_) => {
                    unreachable!("compress_to_decision should not return Trivial")
                }
                SearchStep::Aborted => return Ok(SearchStep::Aborted),
            }
        }
        self.compress_to_decision(ctx, state, size_limit, local_max)
    }

    fn compress_to_decision(
        &self,
        ctx: &ReductionContext,
        mut state: ReductionState,
        size_limit: Option<usize>,
        local_max: &mut usize,
    ) -> Result<SearchStep> {
        loop {
            match self.probe_candidates(ctx, &state, size_limit, local_max)? {
                SearchStep::Trivial(next_state) => {
                    state = next_state;
                    continue;
                }
                SearchStep::Hard(origin, candidates) => {
                    debug!(
                        "{:<12} {:<20} {:>14} | Current size: {}",
                        "[BEAM]",
                        "[>] Hard state:",
                        format!("{}/{}", state.global_seq.len(), state.var_domain.len()),
                        origin.poly.size()
                    );
                    return Ok(SearchStep::Hard(origin, candidates));
                }
                SearchStep::Terminal(state) => return Ok(SearchStep::Terminal(state)),
                SearchStep::Aborted => return Ok(SearchStep::Aborted),
            }
        }
    }

    fn probe_candidates(
        &self,
        ctx: &ReductionContext,
        state: &ReductionState,
        size_limit: Option<usize>,
        local_max: &mut usize,
    ) -> Result<SearchStep> {
        if state.var_domain.candidates().is_empty() {
            return Ok(SearchStep::Terminal(state.clone()));
        }

        let current_size = state.poly.size();
        debug!(
            "{:<12} {:<20} {:>14} | Current size: {}",
            "[BEAM]",
            "[?] Progress:",
            format!("{}/{}", state.global_seq.len(), state.var_domain.len()),
            current_size,
        );
        *local_max = (*local_max).max(current_size);
        let guard = size_limit.map(SizeGuard::new);
        let mut occ_stats = build_occurrence_stats(state.var_domain.candidates(), &state.poly);
        occ_stats.sort_by_key(|(v, count)| {
            if self.no_size_sort {
                *count
            } else {
                let sub_size = ctx.substitutions.get(v).map(|s| s.size()).unwrap_or(0) as u32;
                count * sub_size
            }
        });

        let mut non_trivial = Vec::new();

        for (var, _) in occ_stats {
            let mut engine = ReductionEngine::new("BEAM", ctx, state.clone(), None, size_limit);
            if let Err(_) = engine.reduce_var(var, guard.as_ref()) {
                continue;
            }
            *local_max = (*local_max).max(engine.state.poly.size());

            let ratio = engine.state.poly_ratios.last().copied().unwrap_or_else(|| {
                (engine.state.poly.size() as f64 - current_size as f64) / current_size as f64
            });
            debug!(
                "{:<12} {:<20} {:>14} | Ratio: {:.3}",
                format!("[{}]", engine.name),
                "[?] Probing size:",
                format!("{}", engine.state.poly.size()),
                ratio,
            );
            let next_state = engine.state;
            if next_state.var_domain.candidates().is_empty() {
                debug!(
                    "{:<12} {:<20} {:>14} | Reached terminal by var {}",
                    "[BEAM]",
                    "[*] Probe end:",
                    next_state.poly.size(),
                    var
                );
                return Ok(SearchStep::Terminal(next_state));
            }

            if ratio < self.max_ratio {
                debug!(
                    "{:<12} {:<20} {:>14} | Ratio: {:.3}",
                    format!("[{}]", "BEAM"),
                    "[*] Chosen:",
                    var,
                    ratio,
                );
                return Ok(SearchStep::Trivial(next_state));
            }

            non_trivial.push(next_state);
        }

        if non_trivial.is_empty() {
            Ok(SearchStep::Aborted)
        }else {
            Ok(SearchStep::Hard(state.clone(), non_trivial))
        }
    }

    fn take_top_expansions(
        &self,
        candidates: Vec<ReductionState>,
        limit: usize,
    ) -> Vec<ReductionState> {
        let mut rng = thread_rng();
        let mut scored: Vec<_> = candidates
            .into_iter()
            .map(|state| {
                let ratio = state.poly_ratios.last().copied().unwrap_or(0.0);
                let score = -ratio + sample_gumbel(&mut rng);
                (score, state)
            })
            .collect();

        scored.sort_by(|(lhs_score, _), (rhs_score, _)| rhs_score.total_cmp(lhs_score));
        scored
            .into_iter()
            .take(limit)
            .map(|(_, state)| state)
            .collect()
    }
}

fn sample_gumbel(rng: &mut impl Rng) -> f64 {
    let uniform = rng.gen_range(f64::MIN_POSITIVE..1.0);
    -(-uniform.ln()).ln()
}
