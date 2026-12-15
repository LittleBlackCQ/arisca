use super::{ReductionContext, ReductionState, rules::Rules, sat::SatLearner};
use crate::{
    Result,
    bipoly::{Polynomial, Term, VarId},
    circuit::{Circuit, Cone, Gate, NetLit},
};
use std::time::Instant;

const MIN_TERMS: usize = 100_000;

#[derive(Clone)]
pub struct SimplifyState {
    next_size: usize,
    applied_rules: usize,
}

impl Default for SimplifyState {
    fn default() -> Self {
        Self {
            next_size: MIN_TERMS,
            applied_rules: 0,
        }
    }
}

pub(super) trait PolynomialReducer {
    fn rules(&self) -> &Rules;

    fn normalize(&self, term: Term) -> Option<Term> {
        self.rules().normalize(term)
    }

    fn apply_rules(&self, state: &mut ReductionState, ctx: &ReductionContext) {
        if state.simplify.applied_rules == self.rules().len() {
            return;
        }
        self.rules().apply(&mut state.poly);
        if let Some(modulus) = ctx.modulus {
            state.poly.mod_by_const(modulus);
        }
        state.simplify.applied_rules = self.rules().len();
    }

    fn simplify(
        &mut self,
        state: &mut ReductionState,
        ctx: &ReductionContext,
        scope: &str,
    ) -> Result<()>;

    fn substitute(
        &self,
        state: &mut ReductionState,
        var: VarId,
        replacement: &Polynomial,
        ctx: &ReductionContext,
    ) -> Result<()> {
        let new_vars = replacement.vars();
        let flipped = state
            .flip_manager
            .as_ref()
            .map(|fm| fm.normalize(&var, &new_vars, replacement));
        let replacement = flipped.as_ref().unwrap_or(replacement);
        let mut visited = 0usize;
        state.poly.substitute_by_poly_with(
            &var,
            replacement,
            |result, term, coefficient| -> Result<()> {
                if let Some(term) = self.normalize(term) {
                    result.insert(term, coefficient);
                }
                visited += 1;
                if visited % 4096 == 0 {
                    ctx.check_cancelled()?;
                }
                Ok(())
            },
        )?;

        if let Some(modulus) = ctx.modulus {
            state.poly.mod_by_const(modulus);
        }
        if let Some(fm) = &mut state.flip_manager {
            fm.greedy_flip(&mut state.poly, &new_vars);
        }
        Ok(())
    }
}

pub struct ConeReducer<'a> {
    parent: &'a mut dyn PolynomialReducer,
    pub local: Rules,
}

impl<'a> ConeReducer<'a> {
    pub fn new(parent: &'a mut dyn PolynomialReducer, circuit: &Circuit, cone: &Cone) -> Self {
        Self {
            parent,
            local: Rules::for_cone(circuit, cone),
        }
    }
}

impl PolynomialReducer for ConeReducer<'_> {
    fn rules(&self) -> &Rules {
        self.parent.rules()
    }

    fn normalize(&self, term: Term) -> Option<Term> {
        self.local
            .normalize(term)
            .and_then(|t| self.parent.normalize(t))
    }

    fn simplify(
        &mut self,
        state: &mut ReductionState,
        ctx: &ReductionContext,
        scope: &str,
    ) -> Result<()> {
        if state.global_seq.is_empty() {
            self.local.apply(&mut state.poly);
        }
        self.parent.simplify(state, ctx, scope)
    }
}

pub(super) struct Reducer {
    rules: Rules,
    sat: Option<SatLearner>,
}

impl Reducer {
    pub fn new(circuit: &Circuit, sat: bool) -> Self {
        let cores: Vec<Vec<NetLit>> = circuit
            .nodes()
            .iter()
            .filter(|node| *node.gate() == Gate::HalfAdder)
            .map(|node| {
                let mut core: Vec<_> = node
                    .outputs()
                    .iter()
                    .map(|&net| NetLit::from_positive(net))
                    .collect();
                core.sort_unstable();
                core
            })
            .collect();
        let mut rules = Rules::default();
        for core in &cores {
            rules.add(core);
        }
        Self {
            rules,
            sat: sat.then(|| SatLearner::new(circuit, cores)),
        }
    }
}

impl PolynomialReducer for Reducer {
    fn rules(&self) -> &Rules {
        &self.rules
    }

    fn simplify(
        &mut self,
        state: &mut ReductionState,
        ctx: &ReductionContext,
        scope: &str,
    ) -> Result<()> {
        let start = Instant::now();
        let before = state.poly.size();
        self.apply_rules(state, ctx);
        let Some(sat) = &mut self.sat else {
            return Ok(());
        };
        if state.poly.size() <= state.simplify.next_size {
            return Ok(());
        }
        let poly = &mut state.poly;
        for pairs in [true, false] {
            if poly.size() <= MIN_TERMS {
                break;
            }
            let first_core = sat.cores.len();
            if pairs {
                sat.pairs(poly, ctx)?;
            } else {
                for term in sat.monomials(poly, ctx)? {
                    poly.terms.remove(&term);
                }
            }
            for core in &sat.cores[first_core..] {
                self.rules.add(core);
            }
            self.rules.apply(poly);
            if let Some(modulus) = ctx.modulus {
                poly.mod_by_const(modulus);
            }
        }
        state.simplify.next_size = poly.size().saturating_mul(2).max(MIN_TERMS);
        state.simplify.applied_rules = self.rules.len();
        debug_step!(
            scope; progress; "SAT cores", sat.cores.len();
            "Poly size: {} -> {}, Time: {:.3}s",
            before,
            poly.size(),
            start.elapsed().as_secs_f64()
        );
        Ok(())
    }
}
