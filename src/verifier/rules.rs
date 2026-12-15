use crate::{
    bipoly::{Polynomial, Term, VarId},
    circuit::{Circuit, Cone, Gate, NetLit},
};
use std::{
    collections::{HashMap, HashSet},
    convert::Infallible,
};

#[derive(Default)]
pub struct Rules {
    by_pivot: HashMap<VarId, Vec<Rule>>,
    count: usize,
}

struct Rule {
    required: Vec<VarId>,
    remove: Option<VarId>,
    signature: u128,
}

impl Rules {
    pub fn for_cone(circuit: &Circuit, cone: &Cone) -> Self {
        let mut rules = Self::default();
        let mut conflicts = HashMap::new();
        for &v in &cone.inputs {
            let Some(id) = circuit.nets_at(v).driver() else {
                continue;
            };
            let ha = circuit.nodes_at(id);
            if *ha.gate() == Gate::HalfAdder
                && let [a, b] = ha.outputs()[..]
                && v == a
                && cone.inputs.contains(&b)
            {
                conflicts.insert(a, vec![b]);
                conflicts.insert(b, vec![a]);
            }
        }

        // ab = 0 and x = ac imply xb = 0. Only propagate the first endpoint.
        for &id in &cone.nodes {
            let node = circuit.nodes_at(id);
            let x = node.outputs()[0];
            if x == cone.root {
                continue;
            }
            let mut inherited: Vec<_> = node
                .inputs()
                .iter()
                .filter(|lit| !lit.negative())
                .filter_map(|lit| conflicts.get(&lit.net()))
                .flatten()
                .copied()
                .collect();
            if inherited.is_empty() {
                continue;
            }
            inherited.sort_unstable();
            inherited.dedup();
            for &b in &inherited {
                rules.add(&[NetLit::from_positive(x), NetLit::from_positive(b)]);
            }
            conflicts.insert(x, inherited);
        }
        rules
    }

    pub fn add(&mut self, core: &[NetLit]) {
        let mut negative = core.iter().filter(|lit| lit.negative());
        let remove = negative.next().map(|lit| lit.net());
        if negative.next().is_some() {
            return;
        }
        let mut required: Vec<_> = core.iter().map(|lit| lit.net()).collect();
        required.sort_unstable();
        required.dedup();
        assert!(
            !required.is_empty(),
            "the circuit itself must be satisfiable"
        );
        let rules = self.by_pivot.entry(*required.last().unwrap()).or_default();
        if rules
            .iter()
            .any(|rule| rule.required == required && rule.remove == remove)
        {
            return;
        }
        let signature = Self::signature(&required);
        rules.push(Rule {
            required,
            remove,
            signature,
        });
        self.count += 1;
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn vars(&self) -> HashSet<VarId> {
        self.by_pivot
            .values()
            .flatten()
            .flat_map(|rule| rule.required.iter().copied())
            .collect()
    }

    fn signature(vars: &[VarId]) -> u128 {
        vars.iter().fold(0, |bits, &v| {
            bits | (1u128 << ((v as u32).wrapping_mul(0x9e3779b9) >> 25))
        })
    }

    fn matching_rule(&self, term: &Term, signature: u128) -> Option<&Rule> {
        for var in term.vars().iter().rev() {
            if let Some(rules) = self.by_pivot.get(var) {
                for rule in rules {
                    if rule.signature & !signature == 0
                        && rule.required.iter().all(|v| term.contains(v))
                    {
                        return Some(rule);
                    }
                }
            }
        }
        None
    }

    pub fn normalize(&self, mut term: Term) -> Option<Term> {
        if self.by_pivot.is_empty() {
            return Some(term);
        }
        let signature = Self::signature(term.vars());
        while let Some(rule) = self.matching_rule(&term, signature) {
            match rule.remove {
                Some(var) => term = term.remove_var(&var).unwrap(),
                None => return None,
            }
        }
        Some(term)
    }

    pub fn apply(&self, poly: &mut Polynomial) {
        if self.by_pivot.is_empty() {
            return;
        }
        poly.rewrite_terms::<Infallible>(
            |term| {
                self.matching_rule(term, Self::signature(term.vars()))
                    .is_some()
            },
            |result, term, coefficient| {
                if let Some(term) = self.normalize(term) {
                    result.insert(term, coefficient);
                }
                Ok(())
            },
        )
        .unwrap();
    }
}
