use crate::bipoly::{Polynomial, VarId};
use std::collections::HashSet;

#[derive(Clone)]
pub struct FlipManager {
    pub flipped_vars: HashSet<VarId>,
    fixed_vars: HashSet<VarId>,
}

impl FlipManager {
    pub fn new(mut fixed_vars: HashSet<VarId>) -> Self {
        fixed_vars.insert(0);
        FlipManager {
            flipped_vars: HashSet::new(),
            fixed_vars,
        }
    }

    pub fn is_flip(&self, var: &VarId) -> bool {
        self.flipped_vars.contains(var)
    }

    pub fn fix_vars(&mut self, vars: HashSet<VarId>) {
        self.fixed_vars.extend(vars);
    }

    pub fn normalized_size_bound(&self, root: &VarId, poly: &Polynomial) -> usize {
        if self.flipped_vars.is_empty() {
            return poly.size();
        }

        let mut size = usize::from(self.is_flip(root));
        for term in poly.terms().keys() {
            let mut terms = 1usize;
            for var in term.vars() {
                if self.is_flip(var) {
                    terms = terms.saturating_mul(2);
                }
            }
            size = size.saturating_add(terms);
        }
        size
    }

    pub fn greedy_flip(&mut self, poly: &mut Polynomial, vars: &[VarId]) {
        for v in vars {
            if !self.fixed_vars.contains(v) && !self.flipped_vars.contains(v) {
                let origin_poly = poly.clone();
                poly.neg_var(v);

                let origin_size = origin_poly.size();
                let new_size = poly.size();
                if new_size < origin_size {
                    debug_step!(
                        "FLIP"; step; "Flipped var", v;
                        "Size: {:>4} -> {:<4}", origin_size, new_size
                    );
                    self.flipped_vars.insert(*v);
                } else {
                    *poly = origin_poly;
                }
            }
        }
    }

    pub fn update(&mut self, other: &FlipManager) {
        self.flipped_vars.extend(&other.flipped_vars);
    }

    pub fn normalize(&self, root: &VarId, vars: &[VarId], poly: &Polynomial) -> Polynomial {
        let mut poly = poly.clone();
        for v in vars {
            if self.is_flip(v) {
                poly.neg_var(v);
            }
        }
        if self.is_flip(root) {
            poly.neg_self();
        }
        poly
    }
}
