use super::{ReductionContext, ReductionState, SizeGuard, rules::Rules, sat::SatLearner};
use crate::{
    Result,
    bipoly::{Polynomial, VarId},
    circuit::{Circuit, Gate, NetLit},
};
use std::time::Instant;

const MIN_TERMS: usize = 100_000;

pub(super) trait PolynomialReducer {
    fn rules(&self) -> &Rules;

    fn simplify(
        &mut self,
        _poly: &mut Polynomial,
        _ctx: &ReductionContext,
        _scope: &str,
    ) -> Result<()> {
        Ok(())
    }

    fn substitute(
        &self,
        state: &mut ReductionState,
        var: VarId,
        replacement: &Polynomial,
        guard: Option<&SizeGuard>,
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
                if let Some(term) = self.rules().normalize(term) {
                    result.insert(term, coefficient);
                }
                visited += 1;
                if visited % 4096 == 0 {
                    ctx.check_cancelled()?;
                }
                if let Some(guard) = guard {
                    guard.check(result.size())?;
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

pub(super) struct Reducer {
    rules: Rules,
    sat: Option<SatLearner>,
    next_size: usize,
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
            next_size: MIN_TERMS,
        }
    }
}

impl PolynomialReducer for Reducer {
    fn rules(&self) -> &Rules {
        &self.rules
    }

    fn simplify(
        &mut self,
        poly: &mut Polynomial,
        ctx: &ReductionContext,
        scope: &str,
    ) -> Result<()> {
        let Some(sat) = &mut self.sat else {
            return Ok(());
        };
        if poly.size() <= self.next_size {
            return Ok(());
        }
        let start = Instant::now();
        let before = poly.size();
        self.rules.apply(poly);
        if let Some(modulus) = ctx.modulus {
            poly.mod_by_const(modulus);
        }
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
        self.next_size = poly.size().saturating_mul(2).max(MIN_TERMS);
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
