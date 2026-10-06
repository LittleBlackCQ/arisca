use super::{ReductionContext, SizeGuard};
use crate::{
    Result,
    bipoly::{Polynomial, Term, VarId},
    circuit::{CircuitSat, NetId, NetLit, SatModel, SatResult},
};
use log::debug;
use rug::Integer;
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

const MIN_TERMS: usize = 100_000;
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

pub(super) struct SatReducer {
    sat: CircuitSat,
    nets: HashMap<VarId, NetId>,
    models: ModelCache,
    cores: Vec<Vec<NetLit>>,
    unknown: HashSet<Vec<NetLit>>,
    rules: Rules,
    scans: usize,
    next_size: usize,
}

impl SatReducer {
    pub fn new(ctx: &ReductionContext) -> Self {
        Self {
            sat: CircuitSat::new(ctx.circuit),
            nets: ctx
                .vars
                .iter()
                .enumerate()
                .map(|(net, &var)| (var, net))
                .collect(),
            models: ModelCache::new(ctx.circuit.nets().len()),
            cores: Vec::new(),
            unknown: HashSet::new(),
            rules: Rules::default(),
            scans: 0,
            next_size: MIN_TERMS,
        }
    }

    pub fn has_rules(&self) -> bool {
        !self.rules.is_empty()
    }

    pub fn substitute(
        &self,
        poly: &mut Polynomial,
        var: &VarId,
        replacement: &Polynomial,
        guard: Option<&SizeGuard>,
        ctx: &ReductionContext,
    ) -> Result<()> {
        self.rules
            .substitute(poly, var, replacement, guard, || ctx.check_cancelled())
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
        assumptions.sort_by_key(|lit| (lit.negative(), ctx.vars[lit.net()]));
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
                self.rules.add(&core, ctx.vars);
                self.cores.push(core);
                Status::Zero
            }
            SatResult::Unknown => {
                self.unknown.insert(query.to_vec());
                Status::Unknown
            }
        })
    }

    fn pairs(&mut self, nets: &[NetId], ctx: &ReductionContext) -> Result<()> {
        let mut active = vec![false; ctx.circuit.nets().len()];
        for &net in nets {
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

    fn apply_rules(&self, poly: &mut Polynomial, ctx: &ReductionContext) {
        self.rules.apply(poly);
        if let Some(modulus) = ctx.modulus {
            poly.mod_by_const(modulus);
        }
    }

    pub fn prune(
        &mut self,
        poly: &mut Polynomial,
        ctx: &ReductionContext,
        engine: &str,
    ) -> Result<()> {
        if poly.size() <= self.next_size {
            return Ok(());
        }
        self.scans += 1;
        let start = Instant::now();
        let before = poly.size();
        debug!(
            "{:<12} {:<20} {:>14} | Poly size: {}",
            format!("[{engine}]"),
            "[>] SAT scan:",
            self.scans,
            before
        );
        self.apply_rules(poly, ctx);
        if poly.size() > MIN_TERMS {
            self.learn(poly, ctx)?;
        }
        self.next_size = poly.size().saturating_mul(2).max(MIN_TERMS);
        debug!(
            "{:<12} {:<20} {:>14} | Poly size: {} -> {}, time: {:.3}s, models: {}, cores: {}",
            format!("[{engine}]"),
            "[*] SAT result:",
            self.scans,
            before,
            poly.size(),
            start.elapsed().as_secs_f64(),
            self.models.len,
            self.cores.len()
        );
        Ok(())
    }

    fn learn(&mut self, poly: &mut Polynomial, ctx: &ReductionContext) -> Result<()> {
        let mut counts = HashMap::<VarId, usize>::new();
        for term in poly.terms.keys() {
            for &var in term.vars() {
                *counts.entry(var).or_default() += 1;
            }
        }
        let mut vars: Vec<_> = counts.keys().copied().collect();
        vars.sort_by_key(|&v| (Reverse(counts[&v]), v));
        let nets: Vec<_> = vars.iter().map(|v| self.nets[v]).collect();
        self.pairs(&nets, ctx)?;
        self.apply_rules(poly, ctx);
        if poly.size() <= MIN_TERMS {
            return Ok(());
        }

        let mut groups: Vec<_> = poly
            .terms
            .iter()
            .map(|(term, coefficient)| {
                let mut literals: Vec<_> = term
                    .vars()
                    .iter()
                    .map(|var| NetLit::from_positive(self.nets[var]))
                    .collect();
                literals.sort_unstable();
                Group {
                    literals,
                    coefficient: coefficient.clone(),
                    members: vec![term.clone()],
                }
            })
            .collect();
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
                        for term in &group.members {
                            poly.terms.remove(term);
                        }
                        None
                    } else {
                        Some(group)
                    }
                })
                .collect();
        }
        self.apply_rules(poly, ctx);
        Ok(())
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
            let mut positive: Vec<_> = literals
                .iter()
                .enumerate()
                .filter(|(_, lit)| !lit.negative())
                .collect();
            positive.sort_by_key(|(_, lit)| ctx.vars[lit.net()]);
            for (position, lit) in positive {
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

#[derive(Default)]
struct Rules {
    by_pivot: HashMap<VarId, Vec<Rule>>,
}

struct Rule {
    required: Vec<VarId>,
    remove: Option<VarId>,
    signature: u128,
}

impl Rules {
    fn add(&mut self, core: &[NetLit], vars: &[VarId]) {
        let mut negative = core.iter().filter(|lit| lit.negative());
        let remove = negative.next().map(|lit| vars[lit.net()]);
        if negative.next().is_some() {
            return;
        }
        let mut required: Vec<_> = core.iter().map(|lit| vars[lit.net()]).collect();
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
    }

    fn is_empty(&self) -> bool {
        self.by_pivot.is_empty()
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

    fn normalize(&self, mut term: Term) -> Option<Term> {
        let signature = Self::signature(term.vars());
        while let Some(rule) = self.matching_rule(&term, signature) {
            match rule.remove {
                Some(var) => term = term.remove_var(&var).unwrap(),
                None => return None,
            }
        }
        Some(term)
    }

    fn substitute(
        &self,
        poly: &mut Polynomial,
        var: &VarId,
        replacement: &Polynomial,
        guard: Option<&SizeGuard>,
        check_cancelled: impl Fn() -> Result<()>,
    ) -> Result<()> {
        let mut generated = Polynomial::new();
        let mut visited = 0usize;
        for (term, coefficient) in poly.terms.extract_if(.., |term, _| term.contains(var)) {
            let base = term.remove_var(var).unwrap();
            for (factor, scale) in &replacement.terms {
                if let Some(normal) = self.normalize(base.mul(factor)) {
                    generated.insert(normal, rug::Integer::from(&coefficient * scale));
                }
                visited += 1;
                if visited % 4096 == 0 {
                    check_cancelled()?;
                    if let Some(guard) = guard {
                        guard.check(generated.size())?;
                    }
                }
            }
        }
        if let Some(guard) = guard {
            for (term, coefficient) in generated.terms {
                poly.insert(term, coefficient);
                guard.check(poly.size())?;
            }
        } else {
            poly.add_assign(generated);
        }
        Ok(())
    }

    fn apply(&self, poly: &mut Polynomial) {
        let mut changed = Polynomial::new();
        for (term, coefficient) in poly.terms.extract_if(.., |term, _| {
            self.matching_rule(term, Self::signature(term.vars()))
                .is_some()
        }) {
            if let Some(term) = self.normalize(term) {
                changed.insert(term, coefficient);
            }
        }
        poly.add_assign(changed);
    }
}
