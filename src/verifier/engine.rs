use super::{
    PolynomialReducer, ReductionAction, ReductionContext, ReductionMeta, ReductionPolicy,
    ReductionState, SizeGuard, Substitution, VarDomain, process_cone,
};
use crate::Result;
use crate::bipoly::{Polynomial, VarId};
use crate::json::ToJson;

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

    fn write_partial_meta(&self) -> Result<()> {
        if self.name != "MAIN" {
            return Ok(());
        }
        if let Some(out_path) = &self.ctx.cfg.meta_file {
            ReductionMeta::new(&self.state.global_seq, &self.state.poly_sizes)
                .write_json(out_path)?;
        }
        Ok(())
    }

    fn apply_reduction(
        &mut self,
        var: VarId,
        gate_poly: Polynomial,
        guard: Option<&SizeGuard>,
    ) -> Result<()> {
        debug_step!(self.name; step; "Reducing var", var; "Poly size: {}", gate_poly.size());
        self.reducer
            .substitute(&mut self.state, var, &gate_poly, guard, self.ctx)
    }

    pub fn reduce_var(&mut self, var: VarId, guard: Option<&SizeGuard>) -> Result<()> {
        self.state.var_domain.update(var);
        self.state.global_seq.push(var);

        match self.ctx.substitutions.get(&var) {
            Some(Substitution::Poly(p)) => {
                self.apply_reduction(var, p.clone(), guard)?;
                self.state.poly_sizes.push(self.state.poly.size());
            }
            Some(Substitution::Cone(cone, base_poly)) => {
                self.apply_reduction(var, base_poly.clone(), guard)?;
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

    pub fn run(mut self, policy: &mut dyn ReductionPolicy) -> Result<ReductionState> {
        let mut curr = 0;
        debug_step!(self.name; event; "Starting engine execution...");
        loop {
            self.ctx.check_cancelled()?;
            self.reducer
                .simplify(&mut self.state, self.ctx, &self.name)?;
            if let Some(size_limit) = self.size_limit {
                if self.state.poly.size() > size_limit {
                    self.write_partial_meta()?;
                    return Err(format!("Size limit exceeded: {:?}", self.state.poly.size()).into());
                }
            }
            match policy.next_action(&mut self)? {
                ReductionAction::Stop => {
                    debug_step!(self.name; event; "Engine execution stopped.");
                    break;
                }
                ReductionAction::Reduce(var) => {
                    if let Err(err) = self.reduce_var(var, None) {
                        self.write_partial_meta()?;
                        return Err(err);
                    }
                }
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
