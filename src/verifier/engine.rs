use super::{
    ReductionAction, ReductionContext, ReductionMeta, ReductionPolicy, ReductionState,
    ReductionStats, SizeGuard, Substitution, VarDomain, process_cone,
};
use crate::Result;
use crate::bipoly::{Polynomial, VarId};
use crate::json::ToJson;

use log::debug;

pub struct ReductionEngine<'a> {
    pub name: String,
    pub ctx: &'a ReductionContext<'a>,
    pub stats: Option<&'a mut ReductionStats>,
    pub state: ReductionState,
    pub size_limit: Option<usize>,
}

impl<'a> ReductionEngine<'a> {
    pub fn new(
        name: impl Into<String>,
        ctx: &'a ReductionContext,
        state: ReductionState,
        stats: Option<&'a mut ReductionStats>,
        size_limit: Option<usize>,
    ) -> Self {
        Self {
            name: name.into(),
            ctx,
            state,
            stats,
            size_limit,
        }
    }

    fn normalize(&mut self) {
        if let Some(modulus) = self.ctx.modulus {
            self.state.poly.mod_by_const(modulus);
        }
        self.state.poly.remove_mono_by(|m, _| {
            for pair in m.vars().windows(2) {
                let (var_i, var_j) = (pair[0], pair[1]);
                if var_j >= 0 {
                    return false;
                } else if (var_j - var_i) == 1 {
                    return true;
                }
            }
            false
        });
    }

    fn write_partial_meta(&self) -> Result<()> {
        if self.name != "MAIN" {
            return Ok(());
        }
        if let Some(out_path) = &self.ctx.cfg.meta_file {
            ReductionMeta::new(
                self.ctx.vars,
                &self.state.global_seq,
                self.state.init_poly_size,
                &self.state.poly_ratios,
            )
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
        debug!(
            "{:<12} {:<20} {:>14} | Poly size: {}",
            format!("[{}]", self.name),
            "[~] Reducing var:",
            var,
            gate_poly.size()
        );
        let new_vars = gate_poly.vars();
        let gate_poly = if let Some(fm) = &self.state.flip_manager {
            fm.normalize(&var, &new_vars, &gate_poly)
        } else {
            gate_poly
        };

        if let Some(guard) = guard {
            self.state
                .poly
                .substitute_by_poly_checked(&var, &gate_poly, guard)?;
        } else {
            self.state.poly.substitute_by_poly(&var, &gate_poly);
        }

        self.normalize();

        if let Some(fm) = &mut self.state.flip_manager {
            fm.greedy_flip(&mut self.state.poly, &new_vars);
        }
        Ok(())
    }

    fn resolve_substitution(
        &mut self,
        var: VarId,
        guard: Option<&SizeGuard>,
    ) -> Result<Option<Polynomial>> {
        match self.ctx.substitutions.get(&var) {
            Some(Substitution::Poly(p)) => Ok(Some(p.clone())),
            Some(Substitution::Cone(cone, is_conv, base_poly)) => {
                self.apply_reduction(var, base_poly.clone(), guard)?;
                let (new_poly, cone_seq, poly_ratios) = process_cone(
                    cone,
                    self.state.poly.clone(),
                    *is_conv,
                    self.ctx,
                    self.size_limit,
                    self.state.flip_manager.as_mut(),
                )?;
                self.state.poly = new_poly;
                self.state.global_seq.extend(cone_seq);
                self.state.poly_ratios.extend(poly_ratios);
                Ok(None)
            }
            None => Ok(None),
        }
    }

    pub fn reduce_var(&mut self, var: VarId, guard: Option<&SizeGuard>) -> Result<()> {
        let before_size = self.state.poly.size();
        self.state.var_domain.update(var);

        self.state.global_seq.push(var);

        if let Some(gate_poly) = self.resolve_substitution(var, guard)? {
            self.apply_reduction(var, gate_poly, guard)?;
        };

        let after_size = self.state.poly.size();
        let ratio = if before_size == 0 {
            0.0
        } else {
            (after_size as f64 - before_size as f64) / before_size as f64
        };
        self.state.poly_ratios.push(ratio);

        Ok(())
    }

    pub fn run(mut self, policy: &mut dyn ReductionPolicy) -> Result<ReductionState> {
        let mut curr = 0;
        debug!(
            "{:<12} {:<35} |",
            format!("[{}]", self.name),
            "[>] Starting engine execution..."
        );
        loop {
            match policy.next_action(&mut self)? {
                ReductionAction::Stop => {
                    debug!(
                        "{:<12} {:<35} |",
                        format!("[{}]", self.name),
                        "[>] Engine execution stopped."
                    );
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
            debug!(
                "{:<12} {:<20} {:>14} | Current size: {}",
                format!("[{}]", self.name),
                "[*] Progress:",
                format!("{}/{}", curr, self.state.var_domain.len()),
                self.state.poly.size()
            );

            if let Some(stats) = self.stats.as_mut() {
                stats.update_size(self.state.poly.size());
            }
            if let Some(size_limit) = self.size_limit {
                if self.state.poly.size() > size_limit {
                    self.write_partial_meta()?;
                    return Err(format!("Size limit exceeded: {:?}", self.state.poly.size()).into());
                }
            }
        }
        Ok(self.state)
    }
}
