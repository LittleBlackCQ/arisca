use super::{
    ReductionContext, ReductionEngine, ReductionState, ReductionStats, SizeGuard,
    build_occurrence_stats,
};
use crate::Result;
use crate::config::BeamConfig;
use crate::verifier::topo::VarDomain;

use log::debug;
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
    local_max: usize,
    heat: f64,
}

impl BeamSearch {
    pub fn new(config: BeamConfig) -> Self {
        Self {
            max_ratio: config.max_ratio,
            expansion_width: config.expansion_width,
            frontier_width: config.frontier_width,
            rollout_steps: config.rollout_steps,
            anneal_base: config.anneal_base,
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
        let mut init_heat = 0.0;
        let mut frontier: Vec<FrontierNode> = match self.compress_to_decision(
            ctx,
            init_state,
            size_limit,
            &mut init_max,
            &mut init_heat,
        )? {
            SearchStep::Terminal(state) => return Ok(state),
            SearchStep::Hard(origin, pool) => vec![FrontierNode {
                origin,
                pool,
                local_max: init_max,
                heat: 0.0,
            }],
            SearchStep::Aborted => return Err("Initial state exceeds size limit".into()),
            SearchStep::Trivial(_) => {
                unreachable!("compress_to_decision should not return Trivial")
            }
        };
        if let Some(s) = stats.as_deref_mut() {
            s.update_size(init_max);
        }

        loop {
            ctx.check_cancelled()?;
            let mut outcomes: Vec<FrontierNode> = Vec::new();

            for (beam_idx, entry) in frontier.into_iter().enumerate() {
                let pool_len = entry.pool.len();
                let expansions =
                    self.take_top_expansions(entry.pool, self.expansion_width, entry.heat);
                debug!(
                    "{:<12} {:<20} {:>14} | Candidates: {} -> Sample {:?} (heat:{:.2})",
                    "[BEAM]",
                    "[>] Expand pool:",
                    format!("b:{}", beam_idx),
                    pool_len,
                    expansions
                        .iter()
                        .map(|state| state.global_seq.last().copied().unwrap_or(-1))
                        .collect::<Vec<_>>(),
                    entry.heat,
                );
                for (expansion_idx, candidate) in expansions.into_iter().enumerate() {
                    debug!(
                        "{:<12} {:<20} {:>14} |",
                        "[BEAM]",
                        "[>] Rollout:",
                        format!("b:{} e:{}", beam_idx, expansion_idx),
                    );
                    let mut local_max = 0;
                    let mut heat = entry.heat + HEAT_PER_HARD;
                    match self.rollout(ctx, candidate, size_limit, &mut local_max, &mut heat)? {
                        SearchStep::Terminal(state) => return Ok(state),
                        SearchStep::Hard(origin, pool) => outcomes.push(FrontierNode {
                            origin,
                            pool,
                            local_max,
                            heat,
                        }),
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

            if outcomes.is_empty() {
                return Err("Beam search produced no frontier".into());
            }

            outcomes.sort_by_key(|o| o.origin.poly.size());
            outcomes.truncate(self.frontier_width);

            if let Some(s) = stats.as_deref_mut() {
                if let Some(min_max) = outcomes.iter().map(|o| o.local_max).min() {
                    s.update_size(min_max);
                }
            }

            debug!(
                "{:<12} {:<20} {:>14} | Beam states: {}",
                "[MAIN]",
                "[*] Beam:",
                format!("{}/{}", outcomes.len(), self.frontier_width),
                outcomes
                    .iter()
                    .map(|o| {
                        format!(
                            "p:{}/{} s:{} v:{} heat:{:.2}",
                            o.origin.global_seq.len(),
                            o.origin.var_domain.len(),
                            o.origin.poly.size(),
                            o.origin.global_seq.last().copied().unwrap_or(-1),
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
        local_max: &mut usize,
        heat: &mut f64,
    ) -> Result<SearchStep> {
        for step in 0..self.rollout_steps {
            match self.compress_to_decision(ctx, state, size_limit, local_max, heat)? {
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
                    debug!(
                        "{:<12} {:<20} {:>14} | Candidates: {} -> Greedy {} (ratio:{:.3}, heat:{:.2})",
                        "[BEAM]",
                        "[>] Rollout pick:",
                        format!("{}/{}", step + 1, self.rollout_steps),
                        pool_len,
                        picked.state.global_seq.last().copied().unwrap_or(-1),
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
        self.compress_to_decision(ctx, state, size_limit, local_max, heat)
    }

    fn compress_to_decision(
        &self,
        ctx: &ReductionContext,
        mut state: ReductionState,
        size_limit: Option<usize>,
        local_max: &mut usize,
        heat: &mut f64,
    ) -> Result<SearchStep> {
        loop {
            match self.probe_candidates(ctx, &state, size_limit, local_max)? {
                SearchStep::Trivial(next_state) => {
                    state = next_state;
                    *heat = (*heat - COOL_PER_TRIVIAL).max(0.0);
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
            let sub_size = ctx.substitutions.get(v).map(|s| s.size()).unwrap_or(0) as u32;
            count.saturating_mul(sub_size)
        });

        let mut non_trivial = Vec::new();

        for (var, _) in occ_stats {
            ctx.check_cancelled()?;
            let mut engine = ReductionEngine::new("BEAM", ctx, state.clone(), None, size_limit);
            if let Err(_) = engine.reduce_var(var, guard.as_ref()) {
                continue;
            }
            *local_max = (*local_max).max(engine.state.poly.size());

            let ratio = if current_size == 0 {
                0.0
            } else {
                (engine.state.poly.size() as f64 - current_size as f64) / current_size as f64
            };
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

            non_trivial.push(Expansion {
                state: next_state,
                ratio,
            });
        }

        if non_trivial.is_empty() {
            Ok(SearchStep::Aborted)
        } else {
            Ok(SearchStep::Hard(state.clone(), non_trivial))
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
