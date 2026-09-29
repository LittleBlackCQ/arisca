use super::*;
use std::time::Duration;

type Lit = i32;

fn lit_of(lit: NetLit) -> Lit {
    let var = Lit::try_from(lit.net() + 1).expect("too many circuit nets for SAT");
    if lit.negative() {
        -var
    } else {
        var
    }
}

#[derive(Debug)]
pub enum SatResult {
    Sat(SatModel),
    Unsat(Vec<NetLit>),
    Unknown,
}

#[derive(Clone, Debug)]
pub struct SatModel {
    values: Vec<Option<bool>>,
}

impl SatModel {
    pub fn value(&self, net: NetId) -> Option<bool> {
        self.values.get(net).copied().flatten()
    }

    pub fn satisfies(&self, assumptions: &[NetLit]) -> bool {
        assumptions
            .iter()
            .all(|lit| self.value(lit.net()) == Some(!lit.negative()))
    }
}

/// A reusable solver for a fixed circuit, without constraints on its outputs.
pub struct CircuitSat {
    solver: cadical::Solver,
    num_nets: usize,
}

impl CircuitSat {
    pub fn new(circuit: &Circuit) -> Self {
        let mut sat = Self {
            solver: cadical::Solver::new(),
            num_nets: circuit.nets().len(),
        };
        sat.solver.add_clause([-1]);
        for node in circuit.nodes() {
            let inputs: Vec<_> = node.inputs().iter().copied().map(lit_of).collect();
            let outputs: Vec<_> = node
                .outputs()
                .iter()
                .map(|&net| lit_of(NetLit::from_positive(net)))
                .collect();
            match node.gate() {
                Gate::And => {
                    let (a, b, y) = (inputs[0], inputs[1], outputs[0]);
                    sat.and(a, b, y);
                }
                Gate::Or => {
                    let (a, b, y) = (inputs[0], inputs[1], outputs[0]);
                    sat.and(-a, -b, -y);
                }
                Gate::Xor => {
                    let (a, b, y) = (inputs[0], inputs[1], outputs[0]);
                    sat.xor(a, b, y);
                }
                Gate::Xor3 => {
                    let (a, b, c) = (inputs[0], inputs[1], inputs[2]);
                    let y = outputs[0];
                    sat.xor3(a, b, c, y);
                }
                Gate::Maj => {
                    let (a, b, c) = (inputs[0], inputs[1], inputs[2]);
                    let y = outputs[0];
                    sat.maj(a, b, c, y);
                }
                Gate::HalfAdder => {
                    let (a, b) = (inputs[0], inputs[1]);
                    let (carry, sum) = (outputs[0], outputs[1]);
                    sat.and(a, b, carry);
                    sat.xor(a, b, sum);
                }
                Gate::FullAdder => {
                    let (a, b, carry_in) = (inputs[0], inputs[1], inputs[2]);
                    let (carry_out, sum) = (outputs[0], outputs[1]);
                    sat.maj(a, b, carry_in, carry_out);
                    sat.xor3(a, b, carry_in, sum);
                }
            }
        }
        sat
    }

    fn and(&mut self, a: Lit, b: Lit, y: Lit) {
        self.solver.add_clause([a, -y]);
        self.solver.add_clause([b, -y]);
        self.solver.add_clause([-a, -b, y]);
    }

    fn xor(&mut self, a: Lit, b: Lit, y: Lit) {
        self.solver.add_clause([-a, -b, -y]);
        self.solver.add_clause([a, b, -y]);
        self.solver.add_clause([-a, b, y]);
        self.solver.add_clause([a, -b, y]);
    }

    fn xor3(&mut self, a: Lit, b: Lit, c: Lit, y: Lit) {
        self.solver.add_clause([a, b, c, -y]);
        self.solver.add_clause([a, b, -c, y]);
        self.solver.add_clause([a, -b, c, y]);
        self.solver.add_clause([a, -b, -c, -y]);
        self.solver.add_clause([-a, b, c, y]);
        self.solver.add_clause([-a, b, -c, -y]);
        self.solver.add_clause([-a, -b, c, -y]);
        self.solver.add_clause([-a, -b, -c, y]);
    }

    fn maj(&mut self, a: Lit, b: Lit, c: Lit, y: Lit) {
        self.solver.add_clause([-a, -b, y]);
        self.solver.add_clause([-b, -c, y]);
        self.solver.add_clause([-a, -c, y]);
        self.solver.add_clause([a, b, -y]);
        self.solver.add_clause([b, c, -y]);
        self.solver.add_clause([a, c, -y]);
    }

    pub fn check(
        &mut self,
        assumptions: &[NetLit],
        timeout: Option<Duration>,
    ) -> crate::Result<SatResult> {
        let lits: Vec<Lit> = assumptions
            .iter()
            .map(|&lit| {
                if lit.net() >= self.num_nets {
                    Err(format!("SAT query references invalid net {}", lit.net()).into())
                } else {
                    Ok(lit_of(lit))
                }
            })
            .collect::<crate::Result<_>>()?;
        self.solver
            .set_callbacks(timeout.map(|limit| cadical::Timeout::new(limit.as_secs_f32())));
        Ok(match self.solver.solve_with(lits.iter().copied()) {
            Some(true) => SatResult::Sat(SatModel {
                values: (0..self.num_nets)
                    .map(|net| self.solver.value(lit_of(NetLit::from_positive(net))))
                    .collect(),
            }),
            Some(false) => SatResult::Unsat(
                assumptions
                    .iter()
                    .zip(&lits)
                    .filter(|(_, lit)| self.solver.failed(**lit))
                    .map(|(&assumption, _)| assumption)
                    .collect(),
            ),
            None => SatResult::Unknown,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate_circuit(gate: Gate, polarity: usize) -> Circuit {
        let mut circuit = Circuit::empty();
        let inputs = (0..gate.n_inputs())
            .map(|i| NetLit::new(circuit.add_input(), polarity & (1 << i) != 0))
            .collect();
        for net in circuit.add_gate(gate, inputs) {
            circuit.set_output(net, false);
        }
        circuit
    }

    fn model(sat: &mut CircuitSat, query: &[NetLit]) -> SatModel {
        match sat.check(query, None).unwrap() {
            SatResult::Sat(model) => model,
            result => panic!("expected SAT, got {result:?}"),
        }
    }

    fn core(sat: &mut CircuitSat, query: &[NetLit]) -> Vec<NetLit> {
        match sat.check(query, None).unwrap() {
            SatResult::Unsat(core) => core,
            result => panic!("expected UNSAT, got {result:?}"),
        }
    }

    #[test]
    fn gate_truth_tables() {
        for gate in [
            Gate::And,
            Gate::Or,
            Gate::Xor,
            Gate::Xor3,
            Gate::Maj,
            Gate::HalfAdder,
            Gate::FullAdder,
        ] {
            for polarity in 0..(1 << gate.n_inputs()) {
                let circuit = gate_circuit(gate, polarity);
                let mut sat = CircuitSat::new(&circuit);
                for mask in 0..(1 << gate.n_inputs()) {
                    let mut query: Vec<_> = circuit
                        .inputs()
                        .iter()
                        .enumerate()
                        .map(|(i, &net)| NetLit::new(net, mask & (1 << i) == 0))
                        .collect();
                    let inputs: Vec<_> = (0..gate.n_inputs())
                        .map(|i| (mask ^ polarity) & (1 << i) != 0)
                        .collect();
                    let result = model(&mut sat, &query);
                    for (output, expected) in circuit.outputs().iter().zip(gate.logic(&inputs)) {
                        assert_eq!(
                            result.value(output.net()),
                            Some(expected),
                            "{gate:?}: polarity={polarity}, inputs={mask}"
                        );
                        query.push(NetLit::new(output.net(), expected));
                        core(&mut sat, &query);
                        query.pop();
                    }
                }
            }
        }
    }

    #[test]
    fn core_preserves_assumptions() {
        let circuit = gate_circuit(Gate::And, 0);
        let query = [
            circuit.outputs()[0],
            NetLit::from_negative(circuit.inputs()[0]),
        ];
        let result = core(&mut CircuitSat::new(&circuit), &query);
        assert_eq!(result.len(), 2);
        for lit in &result {
            assert!(query
                .iter()
                .any(|q| q.net() == lit.net() && q.negative() == lit.negative()));
        }
        core(&mut CircuitSat::new(&circuit), &result);
    }

    #[test]
    fn assumptions_do_not_persist() {
        let circuit = gate_circuit(Gate::And, 0);
        let mut sat = CircuitSat::new(&circuit);
        let y = circuit.outputs()[0];
        model(&mut sat, &[y]);
        core(&mut sat, &[y, NetLit::from_negative(circuit.inputs()[0])]);
        model(&mut sat, &[NetLit::from_negative(y.net())]);
    }
}
