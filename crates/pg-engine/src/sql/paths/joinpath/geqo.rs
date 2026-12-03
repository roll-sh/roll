//! The genetic query optimizer (optimizer/geqo, PostgreSQL 18.6): a join problem of
//! geqo_threshold items or more, with geqo on, isn't searched exhaustively. A pool of
//! random tours (orders of the list's relations) is kept by fitness, the cost of the
//! cheapest path of the join relation a tour builds (gimme_tree: each relation joins the
//! first clump of earlier ones it has a join clause with, the clumps left over are joined
//! by force); every generation crosses two tours picked with a linear bias (edge
//! recombination, ERX) and puts the child into the pool. The pool's best tour is the plan.
//!
//! Everything the result depends on is PostgreSQL's: the generator (pg_prng's
//! xoroshiro128** seeded from geqo_seed, so the same query plans the same way every time),
//! the pool's size and generations (geqo_effort, geqo_pool_size, geqo_generations), the
//! selection bias, the order equal tours sort in (pg_qsort), and what a tour's joins
//! leave behind: the join relations of an evaluated tour are dropped, the clauses an
//! equivalence class made and what the clauses' costing cached stay.

use super::*;

/// pg_prng's xoroshiro128** generator.
struct Prng {
    s0: u64,
    s1: u64,
}

impl Prng {
    /// pg_prng_fseed: the state splitmix64 makes of `(2^52 - 1) * seed`.
    fn fseed(seed: f64) -> Prng {
        let mut x = (((1u64 << 52) - 1) as f64 * seed) as i64 as u64;
        let mut splitmix = || {
            x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut v = x;
            v = (v ^ (v >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            v = (v ^ (v >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            v ^ (v >> 31)
        };
        let (mut s0, mut s1) = (splitmix(), splitmix());
        if s0 == 0 && s1 == 0 {
            (s0, s1) = (0x5851_F42D_4C95_7F2D, 0x1405_7B7E_F767_814F);
        }
        Prng { s0, s1 }
    }

    fn next(&mut self) -> u64 {
        let s0 = self.s0;
        let sx = self.s1 ^ s0;
        let val = s0.wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        self.s0 = s0.rotate_left(24) ^ sx ^ (sx << 16);
        self.s1 = sx.rotate_left(37);
        val
    }

    /// geqo_rand (pg_prng_double): in [0, 1).
    fn double(&mut self) -> f64 {
        (self.next() >> 12) as f64 * (1.0 / (1u64 << 52) as f64)
    }

    /// geqo_randint(upper, lower) (pg_prng_uint64_range): in [lower, upper].
    fn int(&mut self, upper: i32, lower: i32) -> i32 {
        if upper <= lower {
            return lower;
        }
        let range = (upper - lower) as u64;
        let rshift = range.leading_zeros();
        loop {
            let val = self.next() >> rshift;
            if val <= range {
                return lower + val as i32;
            }
        }
    }
}

/// The geqo_* settings.
struct Cfg {
    effort: i32,
    pool_size: i32,
    generations: i32,
    bias: f64,
    seed: f64,
}

impl Cfg {
    fn read(ctx: &ExecCtx) -> Cfg {
        let s = ctx.sess.settings.borrow();
        let int = |name: &str, d: i32| s.get_raw(name).and_then(|v| v.parse::<i32>().ok()).unwrap_or(d);
        let float = |name: &str, d: f64| s.get_raw(name).and_then(|v| v.parse::<f64>().ok()).unwrap_or(d);
        Cfg {
            effort: int("geqo_effort", 5),
            pool_size: int("geqo_pool_size", 0),
            generations: int("geqo_generations", 0),
            bias: float("geqo_selection_bias", 2.0),
            seed: float("geqo_seed", 0.0),
        }
    }

    /// gimme_pool_size.
    fn pool(&self, nr_rel: usize) -> usize {
        if self.pool_size >= 2 {
            return self.pool_size as usize;
        }
        let size = 2.0_f64.powf(nr_rel as f64 + 1.0);
        let maxsize = 50 * self.effort;
        if size > maxsize as f64 {
            return maxsize as usize;
        }
        let minsize = 10 * self.effort;
        if size < minsize as f64 {
            return minsize as usize;
        }
        size.ceil() as usize
    }
}

/// A tour (the list's relations by number, from 1) and its fitness.
#[derive(Clone)]
struct Chromo {
    tour: Vec<i32>,
    worth: f64,
}

/// A city's edges in the two parents' tours (a shared one negative).
#[derive(Clone, Copy, Default)]
struct Edge {
    list: [i32; 4],
    total: i32,
    unused: i32,
}

/// init_tour: a random permutation of 1..=n.
fn init_tour(rng: &mut Prng, tour: &mut [i32]) {
    let n = tour.len();
    if n > 0 {
        tour[0] = 1;
    }
    for i in 1..n {
        let j = rng.int(i as i32, 0) as usize;
        if i != j {
            tour[i] = tour[j];
        }
        tour[j] = i as i32 + 1;
    }
}

/// linear_rand: an index into the pool, the better entries likelier by `bias`.
fn linear_rand(rng: &mut Prng, pool_size: usize, bias: f64) -> usize {
    let max = pool_size as f64;
    loop {
        let mut sqrtval = bias * bias - 4.0 * (bias - 1.0) * rng.double();
        if sqrtval > 0.0 {
            sqrtval = sqrtval.sqrt();
        }
        let index = max * (bias - sqrtval) / 2.0 / (bias - 1.0);
        if !(index < 0.0 || index >= max) {
            return index as usize;
        }
    }
}

/// gimme_edge: the edge city1 -> city2 into the table; 0 when it was there (now shared).
fn gimme_edge(city1: i32, city2: i32, table: &mut [Edge]) -> i32 {
    let e = &mut table[city1 as usize];
    let total = e.total as usize;
    if let Some(x) = e.list[..total].iter_mut().find(|x| x.abs() == city2) {
        *x = -city2;
        return 0;
    }
    e.list[e.total as usize] = city2;
    e.total += 1;
    e.unused += 1;
    1
}

/// gimme_edge_table: both tours' edges, each way.
fn gimme_edge_table(tour1: &[i32], tour2: &[i32], table: &mut [Edge]) {
    let n = tour1.len();
    for e in table.iter_mut().skip(1) {
        e.total = 0;
        e.unused = 0;
    }
    for index1 in 0..n {
        let index2 = (index1 + 1) % n;
        gimme_edge(tour1[index1], tour1[index2], table);
        gimme_edge(tour1[index2], tour1[index1], table);
        gimme_edge(tour2[index1], tour2[index2], table);
        gimme_edge(tour2[index2], tour2[index1], table);
    }
}

/// remove_gene: `gene` goes from the edge lists of the cities `edge` (its own entry, as it
/// was) lists.
fn remove_gene(gene: i32, edge: Edge, table: &mut [Edge]) {
    for friend in &edge.list[..edge.unused.max(0) as usize] {
        let other = &mut table[friend.unsigned_abs() as usize];
        let remaining = other.unused.max(0) as usize;
        if let Some(j) = other.list[..remaining].iter().position(|x| x.abs() == gene) {
            other.unused -= 1;
            other.list[j] = other.list[remaining - 1];
        }
    }
}

/// gimme_gene: the next city from `edge`'s list: a shared edge's, else one with the fewest
/// unused edges of its own (a random one of those).
fn gimme_gene(rng: &mut Prng, edge: Edge, table: &[Edge]) -> Option<i32> {
    let mut minimum_edges = 5;
    let mut minimum_count = -1;
    let friends = &edge.list[..edge.unused.max(0) as usize];
    for &friend in friends {
        if friend < 0 {
            return Some(friend.abs());
        }
        let unused = table[friend as usize].unused;
        if unused < minimum_edges {
            minimum_edges = unused;
            minimum_count = 1;
        } else if minimum_count == -1 {
            return None;
        } else if unused == minimum_edges {
            minimum_count += 1;
        }
    }
    let rand_decision = rng.int(minimum_count - 1, 0);
    for &friend in friends {
        if table[friend as usize].unused == minimum_edges {
            minimum_count -= 1;
            if minimum_count == rand_decision {
                return Some(friend);
            }
        }
    }
    None
}

/// edge_failure: a city without unused edges: a random one of those not yet in the tour
/// (with four edges, when there are such).
fn edge_failure(rng: &mut Prng, gene: &[i32], index: usize, table: &[Edge], num_gene: usize) -> Option<i32> {
    let fail_gene = gene[index];
    let mut remaining_edges = 0;
    let mut four_count = 0;
    // (The cities by number, from 1.)
    let cities = || table.iter().enumerate().skip(1).take(num_gene).map(|(i, e)| (i as i32, e));
    for (i, e) in cities() {
        if e.unused != -1 && i != fail_gene {
            remaining_edges += 1;
            if e.total == 4 {
                four_count += 1;
            }
        }
    }
    if four_count != 0 {
        let rand_decision = rng.int(four_count - 1, 0);
        for (i, e) in cities() {
            if i != fail_gene && e.unused != -1 && e.total == 4 {
                four_count -= 1;
                if rand_decision == four_count {
                    return Some(i);
                }
            }
        }
    } else if remaining_edges != 0 {
        let rand_decision = rng.int(remaining_edges - 1, 0);
        for (i, e) in cities() {
            if i != fail_gene && e.unused != -1 {
                remaining_edges -= 1;
                if rand_decision == remaining_edges {
                    return Some(i);
                }
            }
        }
    } else {
        // (Only at the last point of the tour.)
        return cities().find(|(_, e)| e.unused >= 0).map(|(i, _)| i);
    }
    None
}

/// gimme_tour: a child tour from the edge table (ERX), into `new_gene`.
fn gimme_tour(rng: &mut Prng, table: &mut [Edge], new_gene: &mut [i32]) -> Option<()> {
    let num_gene = new_gene.len();
    new_gene[0] = rng.int(num_gene as i32, 1);
    for i in 1..num_gene {
        let prev = new_gene[i - 1] as usize;
        remove_gene(new_gene[i - 1], table[prev], table);
        new_gene[i] = if table[prev].unused > 0 {
            gimme_gene(rng, table[prev], table)?
        } else {
            edge_failure(rng, new_gene, i - 1, table, num_gene)?
        };
        table[prev].unused = -1;
    }
    Some(())
}

/// spread_chromo: `chromo` into the sorted pool, the worst entry out.
fn spread_chromo(chromo: &Chromo, pool: &mut Vec<Chromo>) {
    let size = pool.len();
    if chromo.worth > pool[size - 1].worth {
        return;
    }
    let (mut top, mut mid, mut bot) = (0usize, size / 2, size - 1);
    let index = loop {
        if chromo.worth <= pool[top].worth {
            break top;
        } else if chromo.worth == pool[mid].worth {
            break mid;
        } else if chromo.worth == pool[bot].worth || bot - top <= 1 {
            break bot;
        } else if chromo.worth < pool[mid].worth {
            bot = mid;
            mid = top + (bot - top) / 2;
        } else {
            top = mid;
            mid = top + (bot - top) / 2;
        }
    };
    pool.pop();
    pool.insert(index, chromo.clone());
}

impl Search<'_, '_, '_> {
    /// geqo: the join relation of a list's initial relations by the best tour found.
    pub(super) fn geqo(&mut self, initial: &[usize], top: bool) -> Option<usize> {
        let saved = std::mem::replace(&mut self.in_geqo, true);
        let r = self.geqo_search(initial, top);
        self.in_geqo = saved;
        r
    }

    fn geqo_search(&mut self, initial: &[usize], top: bool) -> Option<usize> {
        let n = initial.len();
        let cfg = Cfg::read(self.pl.ctx);
        let mut rng = Prng::fseed(cfg.seed);
        let pool_size = cfg.pool(n);
        let generations = if cfg.generations > 0 { cfg.generations as usize } else { pool_size };
        // random_init_pool: tours that build a join relation.
        let mut pool: Vec<Chromo> = Vec::with_capacity(pool_size);
        let mut tour = vec![0i32; n];
        let mut bad = 0;
        while pool.len() < pool_size {
            init_tour(&mut rng, &mut tour);
            let worth = self.geqo_eval(initial, &tour, top);
            if worth < f64::MAX {
                pool.push(Chromo { tour: tour.clone(), worth });
            } else {
                bad += 1;
                if pool.is_empty() && bad >= 10000 {
                    return None;
                }
            }
        }
        // sort_pool (once: spread_chromo keeps the order).
        crate::sort::pg_qsort(&mut pool, |a, b| a.worth.partial_cmp(&b.worth).unwrap_or(std::cmp::Ordering::Equal));
        let mut table = vec![Edge::default(); n + 1];
        for _ in 0..generations {
            // geqo_selection.
            let first = linear_rand(&mut rng, pool_size, cfg.bias);
            let mut second = linear_rand(&mut rng, pool_size, cfg.bias);
            if pool_size > 1 {
                while first == second {
                    second = linear_rand(&mut rng, pool_size, cfg.bias);
                }
            }
            let mut kid = pool[first].clone();
            gimme_edge_table(&kid.tour, &pool[second].tour, &mut table);
            gimme_tour(&mut rng, &mut table, &mut kid.tour)?;
            kid.worth = self.geqo_eval(initial, &kid.tour, top);
            spread_chromo(&kid, &mut pool);
        }
        let best = pool.swap_remove(0).tour;
        self.gimme_tree(initial, &best, top)
    }

    /// geqo_eval: a tour's fitness, the total cost of the cheapest path of the join relation
    /// it builds (f64::MAX: it builds none). The join relations made go again.
    fn geqo_eval(&mut self, initial: &[usize], tour: &[i32], top: bool) -> f64 {
        let saved = (self.rels.len(), self.ppi.borrow().len(), self.partial_jobs.len(), self.fdw_rels.len(), self.fdw_tried.len());
        let fitness = self
            .gimme_tree(initial, tour, top)
            .and_then(|r| self.cheapest_total(r))
            .map_or(f64::MAX, |p| p.total);
        self.rels.truncate(saved.0);
        self.rel_map.retain(|_, i| *i < saved.0);
        self.ppi.borrow_mut().truncate(saved.1);
        self.partial_jobs.truncate(saved.2);
        self.fdw_rels.truncate(saved.3);
        self.fdw_tried.truncate(saved.4);
        fitness
    }

    /// gimme_tree: the join relation a tour builds, its relations joined in the tour's
    /// order where a join clause (or a join order restriction) makes that desirable, the
    /// clumps left then joined by force; None when they can't all be joined.
    fn gimme_tree(&mut self, initial: &[usize], tour: &[i32], top: bool) -> Option<usize> {
        let full = initial.iter().fold(0u32, |m, &r| m | self.rels[r].set);
        let mut clumps: Vec<(usize, usize)> = Vec::new();
        for &g in tour {
            let cur = (initial[g as usize - 1], 1);
            clumps = self.merge_clump(clumps, cur, false, full, top);
        }
        if clumps.len() > 1 {
            let mut fclumps = Vec::new();
            for c in clumps {
                fclumps = self.merge_clump(fclumps, c, true, full, top);
            }
            clumps = fclumps;
        }
        match clumps[..] {
            [(r, _)] => Some(r),
            _ => None,
        }
    }

    /// merge_clump: `new` (a join relation and its number of the list's relations) joined
    /// into the first clump it can be, the result merged in turn; else added to the list,
    /// kept by size.
    fn merge_clump(
        &mut self,
        mut clumps: Vec<(usize, usize)>,
        new: (usize, usize),
        force: bool,
        full: u32,
        top: bool,
    ) -> Vec<(usize, usize)> {
        for i in 0..clumps.len() {
            let old = clumps[i];
            let (os, ns) = (self.rels[old.0].set, self.rels[new.0].set);
            if force || self.has_join_clause(os, ns) {
                let before = self.rels.len();
                self.make_join_rel(old.0, new.0);
                // (make_join_rel makes none of an illegal join.)
                let made = (before..self.rels.len()).find(|&r| self.rels[r].set == os | ns);
                if let Some(j) = made {
                    if os | ns != full || !top {
                        self.pw_rel_path(j);
                    }
                    clumps.remove(i);
                    return self.merge_clump(clumps, (j, old.1 + new.1), force, full, top);
                }
            }
        }
        if clumps.is_empty() || new.1 == 1 {
            clumps.push(new);
            return clumps;
        }
        let pos = clumps.iter().position(|c| new.1 > c.1).unwrap_or(clumps.len());
        clumps.insert(pos, new);
        clumps
    }
}
