use super::*;
use std::collections::HashMap;

pub type Lit = i32;

/// Tseitin-generated CNF with net-to-variable mapping.
#[derive(Clone, Debug)]
pub struct SatContext {
    clauses: Vec<Vec<Lit>>,
    net_to_var: HashMap<NetId, Lit>,
    next_var: usize,
}

impl SatContext {
    pub fn new() -> Self {
        let mut net_to_var = HashMap::new();
        net_to_var.insert(0, 1);
        Self { clauses: vec![vec![-1]], net_to_var, next_var: 2 }
    }

    pub fn num_clauses(&self) -> usize { self.clauses.len() }

    pub fn var_of(&self, net: NetId) -> Option<Lit> { self.net_to_var.get(&net).copied() }

    pub fn to_solver(&self) -> cadical::Solver {
        let mut solver: cadical::Solver = cadical::Solver::new();
        for c in &self.clauses { solver.add_clause(c.iter().copied()); }
        solver
    }

    pub fn add_clause_from_lit(&mut self, lits: &[NetLit]) {
        self.clauses.push(lits.iter().map(|&nl| self.lit_of(nl)).collect());
    }

    pub fn add_clause(&mut self, nets: &[NetId]) {
        self.clauses.push(nets.iter().map(|&n| self.lit_of(NetLit::from_positive(n))).collect());
    }

    pub fn add_cones(&mut self, circuit: &Circuit, target_nets: &[NetId]) {
        for &net in target_nets {
            if self.net_to_var.contains_key(&net) { continue; }
            let cone = circuit.get_dfs_cone(net, |n| self.net_to_var.contains_key(n));
            for &n in cone.inputs.iter().chain(cone.nets.iter()) {
                if !self.net_to_var.contains_key(&n) { self.alloc(n); }
            }
            for &nid in &cone.nodes {
                for &o in circuit.nodes_at(nid).outputs() {
                    if !self.net_to_var.contains_key(&o) { self.alloc(o); }
                }
            }
            for &nid in &cone.nodes { self.tseitin_node(circuit.nodes_at(nid)); }
        }
    }

    fn alloc(&mut self, net: NetId) {
        self.net_to_var.insert(net, self.next_var as Lit);
        self.next_var += 1;
    }

    fn lit_of(&self, nl: NetLit) -> Lit {
        let v = self.net_to_var[&nl.net()] as Lit;
        if nl.negative() { -v } else { v }
    }

    fn tseitin_node(&mut self, node: &Node) {
        let out = |i| self.net_to_var[&node.outputs()[i]];
        let inp = |i| self.lit_of(node.inputs()[i]);

        match node.gate() {
            Gate::And => {
                let (a, b, y) = (inp(0), inp(1), out(0));
                self.clauses.extend_from_slice(&[vec![a, -y], vec![b, -y], vec![-a, -b, y]]);
            }
            Gate::Or => {
                let (a, b, y) = (inp(0), inp(1), out(0));
                self.clauses.extend_from_slice(&[vec![-a, y], vec![-b, y], vec![a, b, -y]]);
            }
            Gate::Xor => {
                let (a, b, y) = (inp(0), inp(1), out(0));
                self.clauses.extend_from_slice(&[vec![-a, -b, -y], vec![a, b, -y], vec![-a, b, y], vec![a, -b, y]]);
            }
            Gate::Xor3 => {
                let (a, b, c, y) = (inp(0), inp(1), inp(2), out(0));
                let t = { let v = self.next_var; self.next_var += 1; v as Lit };
                self.clauses.extend_from_slice(&[vec![-a, b, t], vec![a, -b, t], vec![-a, -b, -t], vec![a, b, -t]]);
                self.clauses.extend_from_slice(&[vec![-t, c, y], vec![t, -c, y], vec![-t, -c, -y], vec![t, c, -y]]);
            }
            Gate::Maj => {
                let (a, b, c, y) = (inp(0), inp(1), inp(2), out(0));
                self.clauses.extend_from_slice(&[vec![-a, -b, y], vec![-b, -c, y], vec![-a, -c, y], vec![a, b, -y], vec![b, c, -y], vec![a, c, -y]]);
            }
            Gate::HalfAdder => {
                let (a, b, carry, sum) = (inp(0), inp(1), out(0), out(1));
                self.clauses.extend_from_slice(&[vec![a, -carry], vec![b, -carry], vec![-a, -b, carry]]);
                self.clauses.extend_from_slice(&[vec![-a, -b, -sum], vec![a, b, -sum], vec![-a, b, sum], vec![a, -b, sum]]);
            }
            Gate::FullAdder => {
                let (a, b, ci, carry, sum) = (inp(0), inp(1), inp(2), out(0), out(1));
                let t = { let v = self.next_var; self.next_var += 1; v as Lit };
                self.clauses.extend_from_slice(&[vec![-a, -b, carry], vec![-b, -ci, carry], vec![-a, -ci, carry], vec![a, b, -carry], vec![b, ci, -carry], vec![a, ci, -carry]]);
                self.clauses.extend_from_slice(&[vec![-a, b, t], vec![a, -b, t], vec![-a, -b, -t], vec![a, b, -t]]);
                self.clauses.extend_from_slice(&[vec![-t, ci, sum], vec![t, -ci, sum], vec![-t, -ci, -sum], vec![t, ci, -sum]]);
            }
        }
    }
}

impl Default for SatContext {
    fn default() -> Self { Self::new() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_gate(gate: Gate) {
        let mut c = Circuit::empty();
        let ins: Vec<NetLit> = (0..gate.n_inputs()).map(|_| NetLit::from_positive(c.add_input())).collect();
        let outs = c.add_gate(gate, ins);
        for &o in &outs { c.set_output(o, false); }
        let targets: Vec<NetId> = c.outputs().iter().map(|o| o.net()).collect();
        let mut ctx = SatContext::new();
        ctx.add_cones(&c, &targets);
        for mask in 0..(1 << gate.n_inputs()) {
            let mut s = ctx.to_solver();
            for i in 0..gate.n_inputs() {
                let v = ctx.var_of(c.inputs()[i]).unwrap();
                s.add_clause(if (mask >> i) & 1 != 0 { vec![v] } else { vec![-v] }.iter().copied());
            }
            assert_eq!(s.solve(), Some(true), "{:?}: UNSAT mask={mask}", gate);
            let expected = gate.logic(&(0..gate.n_inputs()).map(|i| (mask >> i) & 1 != 0).collect::<Vec<_>>());
            for (j, &o) in targets.iter().enumerate() {
                assert_eq!(s.value(ctx.var_of(o).unwrap()), Some(expected[j]));
            }
        }
    }

    #[test] fn test_and() { check_gate(Gate::And); }
    #[test] fn test_or() { check_gate(Gate::Or); }
    #[test] fn test_xor() { check_gate(Gate::Xor); }
    #[test] fn test_xor3() { check_gate(Gate::Xor3); }
    #[test] fn test_maj() { check_gate(Gate::Maj); }
    #[test] fn test_ha() { check_gate(Gate::HalfAdder); }
    #[test] fn test_fa() { check_gate(Gate::FullAdder); }

    #[test]
    fn test_net0() {
        let mut c = Circuit::empty();
        let a = c.add_input();
        let out = c.add_gate(Gate::And, vec![NetLit::from_positive(0), NetLit::from_positive(a)]);
        let mut ctx = SatContext::new();
        ctx.add_cones(&c, &[out[0]]);
        ctx.add_clause(&[out[0]]);
        assert_eq!(ctx.to_solver().solve(), Some(false));
    }

    #[test]
    fn test_unsat() {
        let mut c = Circuit::empty();
        let a = c.add_input(); let b = c.add_input();
        let ha = c.add_gate(Gate::HalfAdder, vec![NetLit::from_positive(a), NetLit::from_positive(b)]);
        let out = c.add_gate(Gate::And, vec![NetLit::from_positive(ha[0]), NetLit::from_positive(ha[1])]);
        let mut ctx = SatContext::new();
        ctx.add_cones(&c, &[out[0]]);
        ctx.add_clause(&[out[0]]);
        assert_eq!(ctx.to_solver().solve(), Some(false));
    }
}
