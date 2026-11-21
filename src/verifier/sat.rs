use super::ReductionContext;
use crate::{
    Result,
    bipoly::{Polynomial, Term, VarId},
    circuit::{Circuit, CircuitSat, NetLit, SatModel, SatResult},
};
use rug::Integer;
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

const QUERY_TIMEOUT: Duration = Duration::from_millis(20);
const PHASE_TIMEOUT: Duration = Duration::from_secs(6);

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Status {
    #[default]
    Unknown,
    Zero,
    Reachable,
}

struct Group {
    literals: Vec<NetLit>,
    coefficient: Integer,
    members: Vec<Term>,
}

pub(super) struct SatLearner {
    sat: CircuitSat,
    models: ModelCache,
    pub cores: Vec<Vec<NetLit>>,
    unknown: HashSet<Vec<NetLit>>,
}

impl SatLearner {
    pub fn new(circuit: &Circuit, cores: Vec<Vec<NetLit>>) -> Self {
        Self {
            sat: CircuitSat::new(circuit),
            models: ModelCache::new(circuit.nets().len()),
            cores,
            unknown: HashSet::new(),
        }
    }

    fn check(
        &mut self,
        query: &[NetLit],
        ctx: &ReductionContext,
        deadline: Instant,
    ) -> Result<Status> {
        ctx.check_cancelled()?;
        if self.unknown.contains(query) {
            return Ok(Status::Unknown);
        }
        let mut assumptions = query.to_vec();
        assumptions.sort_by_key(|lit| (lit.negative(), lit.net()));
        let timeout = QUERY_TIMEOUT.min(deadline.saturating_duration_since(Instant::now()));
        if timeout.is_zero() {
            return Ok(Status::Unknown);
        }
        let result = self.sat.check(&assumptions, Some(timeout))?;
        Ok(match result {
            SatResult::Sat(model) => {
                self.models.add_model(&model);
                Status::Reachable
            }
            SatResult::Unsat(mut core) => {
                core.sort_unstable();
                self.cores.push(core);
                Status::Zero
            }
            SatResult::Unknown => {
                self.unknown.insert(query.to_vec());
                Status::Unknown
            }
        })
    }

    pub fn pairs(&mut self, poly: &Polynomial, ctx: &ReductionContext) -> Result<()> {
        let mut counts = HashMap::<VarId, usize>::new();
        for term in poly.terms.keys() {
            for &var in term.vars() {
                *counts.entry(var).or_default() += 1;
            }
        }
        let mut nets: Vec<_> = counts.keys().copied().collect();
        nets.sort_by_key(|&v| (Reverse(counts[&v]), v));
        let mut active = vec![false; ctx.circuit.nets().len()];
        for &net in &nets {
            active[net] = true;
        }
        let mut cores: Vec<_> = self
            .cores
            .iter()
            .enumerate()
            .filter(|(_, core)| core.iter().all(|lit| active[lit.net()]))
            .map(|(i, _)| i)
            .collect();
        let deadline = Instant::now() + PHASE_TIMEOUT;
        'pairs: for j in 1..nets.len() {
            for i in 0..j {
                ctx.check_cancelled()?;
                for (negative_i, negative_j) in [(false, false), (true, false), (false, true)] {
                    if Instant::now() >= deadline {
                        break 'pairs;
                    }
                    let mut query = [
                        NetLit::new(nets[i], negative_i),
                        NetLit::new(nets[j], negative_j),
                    ];
                    query.sort_unstable();
                    if !self.models.reachable(&query)
                        && !cores.iter().any(|&i| contains(&query, &self.cores[i]))
                        && self.check(&query, ctx, deadline)? == Status::Zero
                    {
                        cores.push(self.cores.len() - 1);
                    }
                }
            }
        }
        Ok(())
    }

    fn classify(
        &mut self,
        groups: &[Group],
        ctx: &ReductionContext,
        mixed: bool,
    ) -> Result<Vec<Status>> {
        let deadline = Instant::now() + PHASE_TIMEOUT;
        let mut status = vec![Status::Unknown; groups.len()];
        let mut posts = vec![[Vec::new(), Vec::new()]; ctx.circuit.nets().len()];
        for (i, group) in groups.iter().enumerate() {
            for lit in &group.literals {
                posts[lit.net()][usize::from(lit.negative())].push(i);
            }
        }
        for core in &self.cores {
            mark(core, groups, &posts, &mut status);
        }
        let mut order: Vec<_> = (0..groups.len()).collect();
        order.sort_by_key(|&i| {
            (
                Reverse(if mixed { groups[i].members.len() } else { 1 }),
                groups[i].literals.len(),
                i,
            )
        });
        for i in order {
            ctx.check_cancelled()?;
            if Instant::now() >= deadline {
                break;
            }
            if status[i] != Status::Unknown {
                continue;
            }
            if self.models.reachable(&groups[i].literals) {
                status[i] = Status::Reachable;
                continue;
            }
            if mixed && !groups[i].literals.iter().any(|lit| lit.negative()) {
                continue;
            }
            status[i] = self.check(&groups[i].literals, ctx, deadline)?;
            if status[i] == Status::Zero {
                mark(self.cores.last().unwrap(), groups, &posts, &mut status);
            }
        }
        Ok(status)
    }

    pub fn monomials(&mut self, poly: &Polynomial, ctx: &ReductionContext) -> Result<Vec<Term>> {
        let mut groups: Vec<_> = poly
            .terms
            .iter()
            .map(|(term, coefficient)| {
                let literals = term
                    .vars()
                    .iter()
                    .map(|var| NetLit::from_positive(*var))
                    .collect();
                Group {
                    literals,
                    coefficient: coefficient.clone(),
                    members: vec![term.clone()],
                }
            })
            .collect();
        let mut zero = Vec::new();
        for mixed in [false, true] {
            if mixed {
                groups = factor(groups, ctx)?;
            }
            let status = self.classify(&groups, ctx, mixed)?;
            groups = groups
                .into_iter()
                .zip(status)
                .filter_map(|(group, status)| {
                    if status == Status::Zero {
                        zero.extend(group.members);
                        None
                    } else {
                        Some(group)
                    }
                })
                .collect();
        }
        Ok(zero)
    }
}

fn contains(query: &[NetLit], core: &[NetLit]) -> bool {
    core.len() <= query.len() && core.iter().all(|lit| query.binary_search(lit).is_ok())
}

fn mark(core: &[NetLit], groups: &[Group], posts: &[[Vec<usize>; 2]], status: &mut [Status]) {
    let candidates = core
        .iter()
        .map(|lit| &posts[lit.net()][usize::from(lit.negative())])
        .min_by_key(|post| post.len());
    if let Some(candidates) = candidates {
        for &i in candidates {
            if contains(&groups[i].literals, core) {
                status[i] = Status::Zero;
            }
        }
    } else {
        status.fill(Status::Zero);
    }
}

fn factor(mut groups: Vec<Group>, ctx: &ReductionContext) -> Result<Vec<Group>> {
    let mut lookup: HashMap<_, _> = groups
        .iter()
        .enumerate()
        .map(|(i, g)| (g.literals.clone(), i))
        .collect();
    let mut alive = vec![true; groups.len()];
    loop {
        ctx.check_cancelled()?;
        let mut order: Vec<_> = alive
            .iter()
            .enumerate()
            .filter_map(|(i, &a)| a.then_some(i))
            .collect();
        order.sort_by_key(|&i| (Reverse(groups[i].literals.len()), i));
        let mut merges = 0;
        for i in order {
            if !alive[i] {
                continue;
            }
            let literals = groups[i].literals.clone();
            for (position, lit) in literals.iter().enumerate().filter(|(_, lit)| !lit.negative()) {
                let mut base = literals.clone();
                base.remove(position);
                if let Some(&j) = lookup.get(&base) {
                    let mut sum = Integer::from(&groups[j].coefficient + &groups[i].coefficient);
                    if let Some(modulus) = ctx.modulus {
                        sum %= modulus;
                    }
                    if !sum.is_zero() {
                        continue;
                    }
                    // c*M - c*M*x = c*M*(1-x), also modulo the specification modulus.
                    lookup.remove(&literals);
                    lookup.remove(&base);
                    alive[i] = false;
                    alive[j] = false;
                    base.insert(position, NetLit::from_negative(lit.net()));
                    let mut members = std::mem::take(&mut groups[j].members);
                    members.extend(std::mem::take(&mut groups[i].members));
                    let coefficient = groups[j].coefficient.clone();
                    lookup.insert(base.clone(), groups.len());
                    groups.push(Group {
                        literals: base,
                        coefficient,
                        members,
                    });
                    alive.push(true);
                    merges += 1;
                    break;
                }
            }
        }
        if merges == 0 {
            break;
        }
    }
    Ok(groups
        .into_iter()
        .zip(alive)
        .filter_map(|(g, a)| a.then_some(g))
        .collect())
}

struct ModelCache {
    witnesses: Vec<[Vec<u64>; 2]>,
    len: usize,
}

impl ModelCache {
    fn new(nets: usize) -> Self {
        Self {
            witnesses: vec![[Vec::new(), Vec::new()]; nets],
            len: 0,
        }
    }

    fn add_model(&mut self, model: &SatModel) {
        let word = self.len / 64;
        let bit = 1 << (self.len % 64);
        for (net, columns) in self.witnesses.iter_mut().enumerate() {
            if self.len % 64 == 0 {
                for column in columns.iter_mut() {
                    column.push(0);
                }
            }
            if let Some(value) = model.value(net) {
                columns[usize::from(!value)][word] |= bit;
            }
        }
        self.len += 1;
    }

    fn reachable(&self, query: &[NetLit]) -> bool {
        for word in 0..self.len.div_ceil(64) {
            let mut common = u64::MAX;
            for lit in query {
                common &= self.witnesses[lit.net()][usize::from(lit.negative())][word];
                if common == 0 {
                    break;
                }
            }
            if common != 0 {
                return true;
            }
        }
        false
    }
}
