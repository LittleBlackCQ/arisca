mod beam;
pub mod engine;
pub mod flip;
pub mod guard;
pub mod meta;
pub mod policy;
mod reducer;
mod rules;
mod sat;
pub mod spec;
pub mod topo;

use beam::BeamSearch;
use engine::ReductionEngine;
use flip::FlipManager;
use guard::SizeGuard;
use meta::ReductionMeta;
use policy::{DefaultPolicy, LazyGreedyPolicy, RandomPolicy, ReductionAction, ReductionPolicy};
pub use reducer::SimplifyState;
use reducer::{PolynomialReducer, Reducer};
use spec::ArithmeticSpec;
use topo::{Domain, TopoVar, VarDomain, VecVar};

use crate::{
    Result,
    bipoly::{Polynomial, VarId},
    circuit::{Circuit, Cone, Gate, NetId, NetLit},
    config::{Config, ReductionMode},
    json::ToJson,
};

use rug::Integer;
use std::{
    collections::{HashMap, HashSet},
    sync::atomic::{AtomicBool, Ordering},
};

pub enum Substitution {
    Poly(Polynomial),
    Cone(Cone, Polynomial),
}

impl Substitution {
    pub fn size(&self) -> usize {
        match self {
            Substitution::Poly(p) => p.size(),
            Substitution::Cone(_, p) => p.size(),
        }
    }
}

pub struct ReductionContext<'a> {
    pub circuit: &'a Circuit,
    pub cfg: &'a Config,
    pub modulus: Option<&'a Integer>,
    pub substitutions: HashMap<VarId, Substitution>,
    pub cancelled: Option<&'a AtomicBool>,
}

impl ReductionContext<'_> {
    fn check_cancelled(&self) -> Result<()> {
        if self
            .cancelled
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            Err("Verification cancelled.".into())
        } else {
            Ok(())
        }
    }
}

#[derive(Clone)]
pub struct ReductionState {
    pub poly: Polynomial,
    pub var_domain: Domain,
    pub flip_manager: Option<FlipManager>,
    pub global_seq: Vec<VarId>,
    pub poly_sizes: Vec<usize>,
    pub simplify: SimplifyState,
}

fn literal_to_poly(literal: &NetLit) -> Polynomial {
    let positive = if literal.net() == 0 {
        Polynomial::new()
    } else {
        Polynomial::from_var(literal.net(), Integer::from(1))
    };
    if literal.negative() {
        Polynomial::from_constant(Integer::from(1)) - positive
    } else {
        positive
    }
}

pub fn init_poly_map(circuit: &Circuit) -> HashMap<VarId, Polynomial> {
    let mut poly_map = HashMap::new();

    let two = Integer::from(2);
    let four = Integer::from(4);

    for node in circuit.nodes() {
        let outputs = node.outputs();
        let input_polys: Vec<_> = node.inputs().iter().map(literal_to_poly).collect();

        let mut res = vec![Polynomial::new(); node.gate().n_outputs()];

        match node.gate() {
            Gate::And => {
                res[0] += &input_polys[0] * &input_polys[1];
            }
            Gate::Or => {
                res[0] += &input_polys[0] + &input_polys[1] - (&input_polys[0] * &input_polys[1]);
            }
            Gate::Xor => {
                res[0] += &input_polys[0] + &input_polys[1]
                    - ((&input_polys[0] * &input_polys[1])
                        * Polynomial::from_constant(two.clone()));
            }
            Gate::Xor3 => {
                let ab = &input_polys[0] * &input_polys[1];
                let bc = &input_polys[1] * &input_polys[2];
                let ac = &input_polys[0] * &input_polys[2];
                let abc = &ab * &input_polys[2];
                let sum_linear = &input_polys[0] + &input_polys[1] + &input_polys[2];
                let sum_quad = ab * Polynomial::from_constant(two.clone())
                    + bc * Polynomial::from_constant(two.clone())
                    + ac * Polynomial::from_constant(two.clone());
                let cubic = abc * Polynomial::from_constant(four.clone());

                res[0] += sum_linear - sum_quad + cubic;
            }
            Gate::Maj => {
                let ab = &input_polys[0] * &input_polys[1];
                let bc = &input_polys[1] * &input_polys[2];
                let ac = &input_polys[0] * &input_polys[2];
                let sum_quad = ab.clone() + bc.clone() + ac.clone();
                let cubic = (&ab * &input_polys[2]) * Polynomial::from_constant(two.clone());
                res[0] += sum_quad - cubic;
            }
            Gate::HalfAdder => {
                res[0] += &input_polys[0] * &input_polys[1];
                res[1] += -Polynomial::from_var(outputs[0], two.clone())
                    + (&input_polys[0] + &input_polys[1]);
            }
            Gate::FullAdder => {
                let ab = &input_polys[0] * &input_polys[1];
                let ac = &input_polys[0] * &input_polys[2];
                let bc = &input_polys[1] * &input_polys[2];
                let abc = (&input_polys[0] * &input_polys[1]) * &input_polys[2];
                res[0] += ab + ac + bc - abc * Polynomial::from_constant(two.clone());
                res[1] += -Polynomial::from_var(outputs[0], two.clone())
                    + (&input_polys[0] + &input_polys[1] + &input_polys[2]);
            }
        }

        for (i, &net) in node.outputs().iter().enumerate() {
            poly_map.insert(net, res[i].clone());
        }
    }

    poly_map
}

pub fn find_ffcc(circuit: &Circuit) -> Vec<Cone> {
    let terminals: HashSet<NetId> = circuit
        .nets()
        .iter()
        .enumerate()
        .filter_map(|(net_id, net)| {
            if let Some(driver) = net.driver() {
                if *circuit.nodes_at(driver).gate() != Gate::And {
                    None
                } else if net.loads().len() != 1
                    || circuit
                        .outputs()
                        .iter()
                        .find(|l| l.net() == net_id)
                        .is_some()
                    || *circuit.nodes_at(net.loads()[0]).gate() != Gate::And
                {
                    Some(net_id)
                } else {
                    None
                }
            } else {
                None
            }
        })
        .collect();

    let mut roots = terminals.iter().copied().collect::<Vec<_>>();
    roots.sort_unstable();
    roots
        .into_iter()
        .map(|root| {
            circuit.get_dfs_cone(root, |&net_id| {
                let net = circuit.nets_at(net_id);
                if net_id != root && terminals.contains(&net_id) {
                    true
                } else if let Some(driver) = net.driver() {
                    *circuit.nodes_at(driver).gate() != Gate::And
                } else {
                    true
                }
            })
        })
        .collect()
}

fn build_cone_adj(cone: &Cone, ctx: &ReductionContext) -> HashMap<VarId, Vec<VarId>> {
    cone.nodes
        .iter()
        .filter_map(|&n| {
            let node = ctx.circuit.nodes_at(n);
            if node.outputs()[0] == cone.root {
                return None;
            }
            let out = node.outputs()[0];
            let ins = node
                .inputs()
                .iter()
                .filter(|l| !cone.inputs.contains(&l.net()))
                .map(|l| l.net())
                .collect();
            Some((out, ins))
        })
        .collect()
}

fn process_cone(
    cone: &Cone,
    poly: Polynomial,
    ctx: &ReductionContext,
    size_limit: Option<usize>,
    external_flip: Option<&mut FlipManager>,
    reducer: &mut dyn PolynomialReducer,
    simplify: &SimplifyState,
) -> Result<ReductionState> {
    let mut run_sub = |p: Polynomial,
                       dom: Domain,
                       limit: Option<usize>,
                       policy: &mut dyn ReductionPolicy|
     -> Result<ReductionState> {
        let state = ReductionState {
            poly_sizes: vec![p.size()],
            poly: p,
            var_domain: dom,
            flip_manager: external_flip.as_ref().map(|f| (*f).clone()),
            global_seq: Vec::new(),
            simplify: simplify.clone(),
        };
        let engine =
            ReductionEngine::new(format!("CONE_{}", cone.root), ctx, state, limit, reducer);
        engine.run(policy)
    };
    let adj = build_cone_adj(cone, ctx);
    let topo = TopoVar::new(adj);
    let mut state = if ctx.cfg.delay {
        match ctx.cfg.mode {
            ReductionMode::BFS => run_sub(
                poly,
                Domain::Vec(VecVar::new(topo.bfs())),
                size_limit,
                &mut DefaultPolicy {},
            )?,
            ReductionMode::DFS => run_sub(
                poly,
                Domain::Vec(VecVar::new(topo.dfs())),
                size_limit,
                &mut DefaultPolicy {},
            )?,
            ReductionMode::Random => {
                run_sub(poly, Domain::Topo(topo), size_limit, &mut RandomPolicy {})?
            }
            ReductionMode::Heuristic | ReductionMode::Beam => run_sub(
                poly,
                Domain::Topo(topo),
                size_limit,
                &mut LazyGreedyPolicy::new(ctx.cfg.max_ratio),
            )?,
        }
    } else {
        run_sub(
            poly.clone(),
            Domain::Vec(VecVar::new(topo.bfs())),
            size_limit,
            &mut DefaultPolicy {},
        )
        .or_else(|err| {
            debug_step!(
                format!("CONE_{}", cone.root); fallback; "BFS failed, fallback to DFS";
                "Error: {}", err
            );
            run_sub(
                poly.clone(),
                Domain::Vec(VecVar::new(topo.dfs())),
                size_limit,
                &mut DefaultPolicy {},
            )
        })
        .or_else(|err| {
            debug_step!(
                format!("CONE_{}", cone.root); fallback; "DFS failed, fallback to GREEDY";
                "Error: {}", err
            );
            run_sub(
                poly,
                Domain::Topo(topo),
                size_limit.map(|limit| limit.saturating_mul(10)),
                &mut LazyGreedyPolicy::new(ctx.cfg.max_ratio),
            )
        })?
    };
    if let (Some(ext), Some(sub_fm)) = (external_flip, state.flip_manager.take()) {
        ext.update(&sub_fm);
    }
    Ok(state)
}

pub fn verify(
    circuit: &Circuit,
    cfg: &Config,
    size_limit: Option<usize>,
) -> Result<ReductionState> {
    let state = verify_with_cancel(circuit, cfg, size_limit, None)?;
    if let Some(out_path) = &cfg.meta_file {
        ReductionMeta::new(&state.global_seq, &state.poly_sizes).write_json(out_path)?;
    }
    Ok(state)
}

pub(crate) fn verify_with_cancel(
    circuit: &Circuit,
    cfg: &Config,
    size_limit: Option<usize>,
    cancelled: Option<&AtomicBool>,
) -> Result<ReductionState> {
    if cfg.sat && cfg.flip {
        return Err("SAT learning cannot be combined with flip.".into());
    }
    if matches!(cfg.mode, ReductionMode::Beam)
        && (cfg.beam.expansion_width == 0
            || cfg.beam.frontier_width == 0
            || !cfg.beam.anneal_base.is_finite()
            || cfg.beam.anneal_base < 1.0)
    {
        return Err(
            "Beam widths must be positive and anneal-base must be finite and at least 1.".into(),
        );
    }

    let spec = ArithmeticSpec::new(cfg.spec_str.as_deref(), cfg.signed)?;
    let start_poly = spec.build_golden(circuit.inputs(), circuit.outputs())?;
    let modulus = cfg.modulus.clone().or_else(|| spec.modulus(circuit.outputs()));

    let mut substitutions = HashMap::new();
    for (v, p) in init_poly_map(circuit) {
        substitutions.insert(v, Substitution::Poly(p));
    }

    let mut final_adj: HashMap<VarId, Vec<VarId>> = HashMap::new();

    let mut main_ctx = ReductionContext {
        circuit,
        cfg,
        modulus: modulus.as_ref(),
        substitutions,
        cancelled,
    };

    let mut reducer = Reducer::new(circuit, cfg.sat);
    for cone in find_ffcc(circuit) {
        let root_var = cone.root;
        final_adj.insert(root_var, cone.inputs.clone());
        if cfg.delay {
            if let Some(Substitution::Poly(base_p)) = main_ctx.substitutions.get(&root_var) {
                let base_p = base_p.clone();
                main_ctx
                    .substitutions
                    .insert(root_var, Substitution::Cone(cone, base_p));
            }
        } else {
            if let Some(Substitution::Poly(base_p)) = main_ctx.substitutions.remove(&root_var) {
                let state = process_cone(
                    &cone,
                    base_p,
                    &main_ctx,
                    size_limit,
                    None,
                    &mut reducer,
                    &SimplifyState::default(),
                )?;
                main_ctx
                    .substitutions
                    .insert(root_var, Substitution::Poly(state.poly));
            }
        }
    }

    final_adj.extend(
        circuit
            .nodes()
            .iter()
            .filter(|n| *n.gate() != Gate::And)
            .flat_map(|n| {
                let inputs: Vec<VarId> = n.inputs().iter().map(|l| l.net()).collect();

                n.outputs().iter().scan(inputs, |state, &var| {
                    let vec_val = state.clone();
                    state.push(var);
                    Some((var, vec_val))
                })
            }),
    );

    let main_state = ReductionState {
        poly_sizes: vec![start_poly.size()],
        poly: start_poly,
        var_domain: match cfg.mode {
            ReductionMode::BFS => Domain::Vec(VecVar::new(TopoVar::new(final_adj).bfs())),
            ReductionMode::DFS => Domain::Vec(VecVar::new(TopoVar::new(final_adj).dfs())),
            ReductionMode::Random | ReductionMode::Heuristic | ReductionMode::Beam => {
                Domain::Topo(TopoVar::new(final_adj))
            }
        },
        flip_manager: if cfg.flip {
            Some(FlipManager::new(reducer.rules().vars()))
        } else {
            None
        },
        global_seq: Vec::new(),
        simplify: SimplifyState::default(),
    };

    let mut state = if matches!(cfg.mode, ReductionMode::Beam) {
        BeamSearch::new(cfg.max_ratio, &cfg.beam).run(
            &main_ctx,
            main_state,
            size_limit,
            &mut reducer,
        )?
    } else {
        let mut main_policy: Box<dyn ReductionPolicy> = match cfg.mode {
            ReductionMode::BFS | ReductionMode::DFS => Box::new(DefaultPolicy {}),
            ReductionMode::Random => Box::new(RandomPolicy {}),
            ReductionMode::Heuristic => Box::new(LazyGreedyPolicy::new(cfg.max_ratio)),
            ReductionMode::Beam => unreachable!(),
        };
        let engine = ReductionEngine::new("MAIN", &main_ctx, main_state, size_limit, &mut reducer);
        engine.run(&mut *main_policy)?
    };

    if let Some(modulus) = &modulus {
        state.poly.mod_by_const(modulus);
    }

    Ok(state)
}
