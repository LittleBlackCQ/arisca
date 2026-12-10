use super::{
    PolynomialReducer, ReductionAction, ReductionContext, ReductionPolicy, ReductionState,
    Substitution, VarDomain, process_cone,
};
use crate::Result;
use crate::bipoly::{Polynomial, VarId};
use std::mem;

pub struct ReductionEngine<'a> {
    pub name: String,
    pub ctx: &'a ReductionContext<'a>,
    pub state: ReductionState,
    pub size_limit: Option<usize>,
    reducer: &'a mut dyn PolynomialReducer,
}

impl<'a> ReductionEngine<'a> {
    pub(super) fn new(
        name: impl Into<String>,
        ctx: &'a ReductionContext,
        state: ReductionState,
        size_limit: Option<usize>,
        reducer: &'a mut dyn PolynomialReducer,
    ) -> Self {
        Self {
            name: name.into(),
            ctx,
            state,
            size_limit,
            reducer,
        }
    }

    fn apply_reduction(&mut self, var: VarId, gate_poly: Polynomial) -> Result<()> {
        debug_step!(self.name; step; "Reducing var", var; "Poly size: {}", gate_poly.size());
        self.reducer
            .substitute(&mut self.state, var, &gate_poly, self.ctx)
    }

    pub fn reduce_var(&mut self, var: VarId) -> Result<()> {
        self.state.var_domain.update(var);
        self.state.global_seq.push(var);

        match self.ctx.substitutions.get(&var) {
            Some(Substitution::Poly(p)) => {
                self.apply_reduction(var, p.clone())?;
                self.state.poly_sizes.push(self.state.poly.size());
            }
            Some(Substitution::Cone(cone, base_poly)) => {
                self.apply_reduction(var, base_poly.clone())?;
                let state = process_cone(
                    cone,
                    self.state.poly.clone(),
                    self.ctx,
                    self.size_limit,
                    self.state.flip_manager.as_mut(),
                    self.reducer,
                    &self.state.simplify,
                )?;
                self.state.poly = state.poly;
                self.state.global_seq.extend(state.global_seq);
                self.state.poly_sizes.extend(state.poly_sizes);
                self.state.simplify = state.simplify;
            }
            None => self.state.poly_sizes.push(self.state.poly.size()),
        }

        Ok(())
    }

    pub fn probe_var(&mut self, var: VarId) -> Result<ReductionState> {
        let candidate = self.state.clone();
        let original = mem::replace(&mut self.state, candidate);
        let result = self.reduce_var(var);
        let candidate = mem::replace(&mut self.state, original);
        result.map(|()| candidate)
    }

    pub fn run(mut self, policy: &mut dyn ReductionPolicy) -> Result<ReductionState> {
        let mut curr = 0;
        debug_step!(self.name; event; "Starting engine execution...");
        loop {
            self.ctx.check_cancelled()?;
            self.reducer
                .simplify(&mut self.state, self.ctx, &self.name)?;
            if let Some(size_limit) = self.size_limit {
                if self.state.poly.size() > size_limit {
                    return Err(format!("Size limit exceeded: {:?}", self.state.poly.size()).into());
                }
            }
            match policy.next_action(&mut self)? {
                ReductionAction::Stop => {
                    debug_step!(self.name; event; "Engine execution stopped.");
                    break;
                }
                ReductionAction::Reduce(var) => self.reduce_var(var)?,
                ReductionAction::Replace(state) => {
                    self.state = state;
                }
                ReductionAction::Skip => {}
            }

            curr += 1;
            debug_step!(
                self.name; progress; "Progress", format!("{}/{}", curr, self.state.var_domain.len());
                "Current size: {}", self.state.poly.size()
            );
        }
        Ok(self.state)
    }
}
