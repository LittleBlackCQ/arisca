use super::{ReductionContext, ReductionState, SizeGuard};
use crate::{
    Result,
    bipoly::{Polynomial, Term, VarId},
};
use rug::Integer;

pub(super) trait PolynomialReducer {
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
        substitute(state, var, replacement, guard, ctx, Polynomial::insert)
    }
}

pub(super) struct BasicReducer;

impl PolynomialReducer for BasicReducer {}

pub(super) fn substitute(
    state: &mut ReductionState,
    var: VarId,
    replacement: &Polynomial,
    guard: Option<&SizeGuard>,
    ctx: &ReductionContext,
    mut insert: impl FnMut(&mut Polynomial, Term, Integer),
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
            insert(result, term, coefficient);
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
    state.poly.remove_mono_by(|term, _| {
        term.vars()
            .windows(2)
            .take_while(|pair| pair[1] < 0)
            .any(|pair| pair[1] - pair[0] == 1)
    });
    if let Some(fm) = &mut state.flip_manager {
        fm.greedy_flip(&mut state.poly, &new_vars);
    }
    Ok(())
}
