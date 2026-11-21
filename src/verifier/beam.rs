use super::{
    PolynomialReducer, ReductionContext, ReductionEngine, ReductionState, SizeGuard,
    policy::build_occurrence_stats,
};
use crate::Result;
use crate::config::BeamConfig;
use crate::verifier::topo::VarDomain;

use rand::{Rng, thread_rng};

pub struct BeamSearch {
    max_ratio: f64,
    expansion_width: usize,
    frontier_width: usize,
    rollout_steps: usize,
    anneal_base: f64,
}

const HEAT_PER_HARD: f64 = 1.0;
const COOL_PER_TRIVIAL: f64 = 0.1;
const HEAT_CAP: f64 = 20.0;

enum SearchStep {
    Trivial(ReductionState),
    Terminal(ReductionState),
    Hard(ReductionState, Vec<Expansion>),
    Aborted,
}

struct Expansion {
    state: ReductionState,
    ratio: f64,
}

struct FrontierNode {
    origin: ReductionState,
    pool: Vec<Expansion>,
    heat: f64,
}

impl FrontierNode {
    fn refresh(&mut self, ctx: &ReductionContext, reducer: &dyn PolynomialReducer) {
        reducer.apply_rules(&mut self.origin, ctx);
        let size = self.origin.poly.size();
        for expansion in &mut self.pool {
            reducer.apply_rules(&mut expansion.state, ctx);
            expansion.ratio = if size == 0 {
                0.0
            } else {
                (expansion.state.poly.size() as f64 - size as f64) / size as f64
            };
        }
    }
}

impl BeamSearch {
    pub fn new(max_ratio: f64, config: &BeamConfig) -> Self {
        Self {
            max_ratio,
            expansion_width: config.expansion_width as usize,
            frontier_width: config.frontier_width as usize,
            rollout_steps: config.rollout_steps,
            anneal_base: config.anneal_base,
        }
    }

    pub fn run(
        &self,
        ctx: &ReductionContext,
        init_state: ReductionState,
        size_limit: Option<usize>,
        reducer: &mut dyn PolynomialReducer,
    ) -> Result<ReductionState> {
        let mut init_heat = 0.0;
        let mut frontier: Vec<FrontierNode> = match self.compress_to_decision(
            ctx,
            init_state,
            size_limit,
            &mut init_heat,
            reducer,
        )? {
            SearchStep::Terminal(state) => return Ok(state),
            SearchStep::Hard(origin, pool) => vec![FrontierNode {
                origin,
                pool,
                heat: 0.0,
            }],
            SearchStep::Aborted => return Err("Initial state exceeds size limit".into()),
            SearchStep::Trivial(_) => {
                unreachable!("compress_to_decision should not return Trivial")
            }
        };
        loop {
            ctx.check_cancelled()?;
            let mut outcomes: Vec<FrontierNode> = Vec::new();

            for (beam_idx, mut entry) in frontier.into_iter().enumerate() {
                entry.refresh(ctx, reducer);
                let pool_len = entry.pool.len();
                let expansions =
                    self.take_top_expansions(entry.pool, self.expansion_width, entry.heat);
                debug_step!(
                    "BEAM"; event; "Expand pool",
                    format!("b:{}", beam_idx); "Candidates: {} -> Sample {:?} (heat:{:.2})",
                    pool_len,
                    expansions
                        .iter()
                        .map(|state| state.global_seq.last().copied().unwrap_or_default())
                        .collect::<Vec<_>>(),
                    entry.heat,
                );
                for (expansion_idx, candidate) in expansions.into_iter().enumerate() {
                    debug_step!(
                        "BEAM"; event; "Rollout";
                        "b:{} e:{}", beam_idx, expansion_idx
                    );
                    let mut heat = entry.heat + HEAT_PER_HARD;
                    match self.rollout(ctx, candidate, size_limit, &mut heat, reducer)? {
                        SearchStep::Terminal(state) => return Ok(state),
                        SearchStep::Hard(origin, pool) => {
                            outcomes.push(FrontierNode { origin, pool, heat })
                        }
                        SearchStep::Aborted => {
                            debug_step!(
                                "BEAM"; fallback; "Rollout aborted";
                                "b:{} e:{}", beam_idx, expansion_idx
                            );
                        }
                        SearchStep::Trivial(_) => {
                            unreachable!("rollout should end at a decision point")
                        }
                    }
                }
            }

            if outcomes.is_empty() {
                return Err("Beam search produced no frontier".into());
            }

            for entry in &mut outcomes {
                entry.refresh(ctx, reducer);
            }
            outcomes.sort_by_key(|o| o.origin.poly.size());
            outcomes.truncate(self.frontier_width);

            debug_step!(
                "MAIN"; progress; "Beam", format!("{}/{}", outcomes.len(), self.frontier_width);
                "Beam states: {}",
                outcomes
                    .iter()
                    .map(|o| {
                        format!(
                            "p:{}/{} s:{} v:{} heat:{:.2}",
                            o.origin.global_seq.len(),
                            o.origin.var_domain.len(),
                            o.origin.poly.size(),
                            o.origin.global_seq.last().copied().unwrap_or_default(),
                            o.heat,
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("; ")
            );

            frontier = outcomes;
        }
    }

    fn rollout(
        &self,
        ctx: &ReductionContext,
        mut state: ReductionState,
        size_limit: Option<usize>,
        heat: &mut f64,
        reducer: &mut dyn PolynomialReducer,
    ) -> Result<SearchStep> {
        for step in 0..self.rollout_steps {
            match self.compress_to_decision(ctx, state, size_limit, heat, reducer)? {
                SearchStep::Terminal(state) => return Ok(SearchStep::Terminal(state)),
                SearchStep::Hard(_, candidates) => {
                    let pool_len = candidates.len();
                    let Some(picked) = candidates
                        .into_iter()
                        .min_by(|lhs, rhs| lhs.ratio.total_cmp(&rhs.ratio))
                    else {
                        return Err("Hard state has no expandable candidates".into());
                    };
                    *heat += HEAT_PER_HARD;
                    debug_step!(
                        "BEAM"; event; "Rollout pick", format!("{}/{}", step + 1, self.rollout_steps);
                        "Candidates: {} -> Greedy {} (ratio:{:.3}, heat:{:.2})",
                        pool_len,
                        picked.state.global_seq.last().copied().unwrap_or_default(),
                        picked.ratio,
                        *heat,
                    );
                    state = picked.state;
                }
                SearchStep::Trivial(_) => {
                    unreachable!("compress_to_decision should not return Trivial")
                }
                SearchStep::Aborted => return Ok(SearchStep::Aborted),
            }
        }
        self.compress_to_decision(ctx, state, size_limit, heat, reducer)
    }

    fn compress_to_decision(
        &self,
        ctx: &ReductionContext,
        mut state: ReductionState,
        size_limit: Option<usize>,
        heat: &mut f64,
        reducer: &mut dyn PolynomialReducer,
    ) -> Result<SearchStep> {
        loop {
            ctx.check_cancelled()?;
            reducer.simplify(&mut state, ctx, "BEAM")?;
            if size_limit.is_some_and(|limit| state.poly.size() > limit) {
                return Ok(SearchStep::Aborted);
            }
            match self.probe_candidates(ctx, &state, size_limit, reducer)? {
                SearchStep::Trivial(next_state) => {
                    state = next_state;
                    *heat = (*heat - COOL_PER_TRIVIAL).max(0.0);
                    continue;
                }
                SearchStep::Hard(origin, candidates) => {
                    debug_step!(
                        "BEAM"; event; "Hard state", format!("{}/{}", state.global_seq.len(), state.var_domain.len());
                        "Current size: {}",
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
        reducer: &mut dyn PolynomialReducer,
    ) -> Result<SearchStep> {
        if state.var_domain.candidates().is_empty() {
            return Ok(SearchStep::Terminal(state.clone()));
        }

        let current_size = state.poly.size();
        debug_step!(
            "BEAM"; probe; "Progress", format!("{}/{}", state.global_seq.len(), state.var_domain.len());
            "Current size: {}",
            current_size,
        );
        let guard = size_limit.map(SizeGuard::new);
        let mut occ_stats = build_occurrence_stats(state.var_domain.candidates(), &state.poly);
        occ_stats.sort_by_key(|(v, count)| {
            let sub_size = ctx.substitutions.get(v).map(|s| s.size()).unwrap_or(0) as u32;
            count.saturating_mul(sub_size)
        });

        let mut entry = FrontierNode {
            origin: state.clone(),
            pool: Vec::new(),
            heat: 0.0,
        };
        for (var, _) in occ_stats {
            ctx.check_cancelled()?;
            let rules_before = reducer.rules().len();
            let mut engine =
                ReductionEngine::new("BEAM", ctx, entry.origin.clone(), size_limit, reducer);
            let result = engine.reduce_var(var, guard.as_ref());
            let candidate = engine.state;
            ctx.check_cancelled()?;
            let accepted =
                result.is_ok() && !size_limit.is_some_and(|limit| candidate.poly.size() > limit);
            if accepted {
                let size = entry.origin.poly.size();
                entry.pool.push(Expansion {
                    ratio: if size == 0 {
                        0.0
                    } else {
                        (candidate.poly.size() as f64 - size as f64) / size as f64
                    },
                    state: candidate,
                });
            }
            if reducer.rules().len() != rules_before {
                entry.refresh(ctx, reducer);
            }
            if accepted {
                let candidate = entry.pool.last().unwrap();
                debug_step!(
                    "BEAM"; probe; "Probing size", candidate.state.poly.size();
                    "Ratio: {:.3}", candidate.ratio
                );
                if candidate.state.var_domain.candidates().is_empty() {
                    return Ok(SearchStep::Terminal(entry.pool.pop().unwrap().state));
                }
            }
            if let Some(index) = entry
                .pool
                .iter()
                .position(|candidate| candidate.ratio < self.max_ratio)
            {
                let candidate = entry.pool.swap_remove(index);
                debug_step!("BEAM"; progress; "Chosen size", candidate.state.poly.size(); "Ratio: {:.3}", candidate.ratio);
                return Ok(SearchStep::Trivial(candidate.state));
            }
        }
        if entry.pool.is_empty() {
            Ok(SearchStep::Aborted)
        } else {
            Ok(SearchStep::Hard(entry.origin, entry.pool))
        }
    }

    fn take_top_expansions(
        &self,
        candidates: Vec<Expansion>,
        limit: usize,
        heat: f64,
    ) -> Vec<ReductionState> {
        let mut rng = thread_rng();
        let beta = self.anneal_base.powf(heat.min(HEAT_CAP));
        let mut scored: Vec<_> = candidates
            .into_iter()
            .map(|expansion| {
                let score = -expansion.ratio * beta + sample_gumbel(&mut rng);
                (score, expansion.state)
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
