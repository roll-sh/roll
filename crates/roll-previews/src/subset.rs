//! A subset's size before it runs (Tonic's and Neosync's estimates): from the parent's catalog
//! statistics alone ([`Stats`], read by the product's [`crate::ports::Brancher::subset_stats`]),
//! never a scan of its rows, the rows each table of a subset would keep under a set of rules
//! ([`crate::settings::SubsetRule`]), the total against the cap, and whether it's likely past the
//! cap or the deadline.
//!
//! Each table's own share is its rule's: `all` its rows, a share that share of them, a `where`
//! the planner's estimate for it (`EXPLAIN`, made by the product as the subset's reading role) or,
//! when there isn't one, every row (said in a warning). Then, as the subset follows its foreign
//! keys: down to `children` from rows kept for their own sake (a child's row comes when the row
//! it references does), and up from every kept row to the rows it references. Up a key, `k` kept
//! rows referencing `d` distinct values of the parent (the column's `n_distinct`, else the
//! parent's rows) are taken to reach `d·(1 − (1 − 1/d)^k)` of them: references spread evenly,
//! which reaches the most rows a share of `k` can. So the total is an estimate that leans high
//! where the data is skewed, and only as good as the last `ANALYZE`.

use crate::settings::{SubsetRule, TableRule};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The rows a subset keeps and copies a second, end to end (choosing them, following their keys,
/// copying them), from the subset measured in docs/previews.md (155,726 rows in 16–24 s on a
/// debug build under load): slower than a release build, so a deadline it warns of is likely.
pub const ROWS_PER_S: f64 = 10_000.0;

/// The rows a scan of a table without an index on a key's columns reads a second (a sequential
/// scan with a hash join on one batch of row ids).
pub const SCANNED_PER_S: f64 = 1_000_000.0;

/// A subset's limits on the parent, as the product enforces them.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    /// The most rows a subset keeps.
    pub max_rows: u64,
    /// Choosing and copying the rows, in all.
    pub deadline_s: u64,
    /// Each statement on the parent.
    pub statement_s: u64,
    /// Row ids per statement a foreign key is followed with.
    pub batch: u64,
}

/// What the parent's catalog says, for [`estimate`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    /// Its tables as rules name them (a partitioned table once, its partitions' rows summed).
    pub tables: Vec<Table>,
    /// Its foreign keys between those tables, and the relations the database doesn't declare
    /// (`crate::settings::Relation`) as keys.
    pub keys: Vec<Key>,
    pub limits: Option<Limits>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Table {
    /// `schema.table`.
    pub name: String,
    /// `pg_class.reltuples` (summed over partitions), or the activity statistics' live rows for a
    /// table never analyzed.
    pub rows: f64,
    pub analyzed: bool,
    /// An extension's: copied whole unless a rule says otherwise.
    pub extension: bool,
    /// For a `where` rule: the planner's estimate of the rows it keeps, or why there's none.
    pub r#where: Option<Result<f64, String>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Key {
    /// The referencing table and the one it references, `schema.table`.
    pub child: String,
    pub parent: String,
    /// The referencing columns.
    pub columns: Vec<String>,
    /// An index on the child leads with those columns (following the key down needs one, or
    /// every batch scans the child).
    pub indexed: bool,
    /// The distinct values in the child's column (a one-column key's `n_distinct`, as a count).
    pub distinct: Option<f64>,
    /// The share of the child's rows whose key is null (they reference nothing).
    pub null_frac: f64,
}

/// What a subset would keep (`POST /v1/previews/projects/{project}/subset-estimate`).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Estimate {
    /// Every table, the most kept first.
    pub tables: Vec<TableEstimate>,
    /// Rows kept in all, against [`Limits::max_rows`].
    pub total: u64,
    pub max_rows: u64,
    /// `total` as a share of `max_rows` (1 is the cap).
    pub of_cap: f64,
    /// How long choosing and copying them would take, about, against [`Limits::deadline_s`].
    pub seconds: u64,
    pub deadline_s: u64,
    pub over_cap: bool,
    pub over_deadline: bool,
    /// Always true: from statistics, never the rows.
    pub estimated: bool,
    /// What makes the estimate less sure, or the subset slower, each one line.
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TableEstimate {
    pub table: String,
    /// The parent's rows.
    pub rows: u64,
    /// Kept for its own rule (`null`: a `where` the planner couldn't estimate, counted whole).
    pub own: Option<u64>,
    /// Kept in all: its own, its children's, and what kept rows reference.
    pub kept: u64,
    /// Every row is kept (`all`, `100%`, an extension's table): copied without a list.
    pub whole: bool,
    /// Its rule as it applies: `all`, `none`, `5%`, `where`, `children` (only with its parents),
    /// `extension`.
    pub rule: String,
}

/// Rounds until the shares stop moving.
const ROUNDS: usize = 200;

/// The rows `rules` would keep of a parent with `stats`; an error for rules the subset itself
/// would refuse (a table the parent doesn't have, a child with no key to the table it's named to
/// come with).
pub fn estimate(stats: &Stats, rules: &SubsetRule) -> Result<Estimate, String> {
    let limits = stats.limits.ok_or("the product doesn't say a subset's limits")?;
    let at: BTreeMap<&str, usize> = stats.tables.iter().enumerate().map(|(i, t)| (t.name.as_str(), i)).collect();
    let find = |name: &str| at.get(name).copied().ok_or_else(|| format!("the subset's rules name {name}, which isn't a table of the parent's"));
    for name in rules.tables.keys() {
        find(name)?;
    }
    let mut comes_with: Vec<Vec<usize>> = vec![Vec::new(); stats.tables.len()];
    for (child, parents) in &rules.children {
        let c = find(child)?;
        for p in parents {
            let p = find(p)?;
            if !stats.keys.iter().any(|k| k.child == stats.tables[c].name && k.parent == stats.tables[p].name) {
                return Err(format!("the subset's rules have {child} come with {}, but no foreign key of {child}'s references it", stats.tables[p].name));
            }
            comes_with[c].push(p);
        }
    }
    let keys: Vec<(usize, usize, &Key)> = stats.keys.iter().filter_map(|k| Some((*at.get(k.child.as_str())?, *at.get(k.parent.as_str())?, k))).collect();
    let rows: Vec<f64> = stats.tables.iter().map(|t| t.rows.max(0.0)).collect();
    let mut warnings = Vec::new();

    // Each table's own share.
    let mut whole = vec![false; rows.len()];
    let mut own_unknown = vec![false; rows.len()];
    let mut labels = Vec::with_capacity(rows.len());
    let own: Vec<f64> = stats
        .tables
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let (share, label) = match rules.tables.get(&t.name) {
                Some(_) => match rules.table(&t.name) {
                    TableRule::All => (1.0, "all".to_string()),
                    TableRule::Percent(p) if p <= 0.0 => (0.0, "none".into()),
                    TableRule::Percent(p) => (p / 100.0, format!("{p}%")),
                    TableRule::Where(_) => match &t.r#where {
                        Some(Ok(n)) if rows[i] > 0.0 => ((n / rows[i]).clamp(0.0, 1.0), "where".into()),
                        Some(Ok(_)) => (0.0, "where".into()),
                        why => {
                            own_unknown[i] = true;
                            let why = match why {
                                Some(Err(why)) => why.clone(),
                                _ => "it wasn't estimated".into(),
                            };
                            warnings.push(format!("{}'s where couldn't be estimated ({why}): counted as every row", t.name));
                            (1.0, "where".into())
                        }
                    },
                },
                None if t.extension => (1.0, "extension".into()),
                None if !comes_with[i].is_empty() => (0.0, "children".into()),
                None => (rules.percent / 100.0, format!("{}%", rules.percent)),
            };
            whole[i] = share >= 1.0 && !own_unknown[i];
            labels.push(label);
            share
        })
        .collect();

    // Kept for their own sake: a table's own, then a child's rows whose parent is (down its keys
    // to the tables it's named to come with). A row not kept is one no such key brought.
    let mut subject = own.clone();
    for _ in 0..ROUNDS {
        let mut moved = 0.0f64;
        for (c, parents) in comes_with.iter().enumerate() {
            if parents.is_empty() {
                continue;
            }
            let mut missed = 1.0 - own[c];
            for &(kc, kp, k) in &keys {
                if kc == c && parents.contains(&kp) {
                    missed *= 1.0 - subject[kp] * (1.0 - k.null_frac.clamp(0.0, 1.0));
                }
            }
            let s = (1.0 - missed).clamp(0.0, 1.0);
            moved = moved.max((s - subject[c]).abs());
            subject[c] = s;
        }
        if moved < 1e-9 {
            break;
        }
    }

    // Kept in all: those, and every row a kept row references, up to the roots.
    let mut kept = subject.clone();
    for _ in 0..ROUNDS {
        let mut moved = 0.0f64;
        for p in 0..rows.len() {
            if rows[p] <= 0.0 {
                continue;
            }
            let mut missed = 1.0 - subject[p];
            for &(kc, kp, k) in &keys {
                if kp != p {
                    continue;
                }
                // A child's rows this key brought down reference rows already kept.
                let live = 1.0 - k.null_frac.clamp(0.0, 1.0);
                let down = if comes_with[kc].contains(&p) { subject[p] * live } else { 0.0 };
                let refs = (kept[kc] * live - down).max(0.0) * rows[kc];
                let d = k.distinct.unwrap_or(rows[p]).clamp(1.0, rows[p].max(1.0));
                let reached = d * (1.0 - (1.0 - 1.0 / d).powf(refs));
                missed *= 1.0 - (reached / rows[p]).clamp(0.0, 1.0);
            }
            let k = (1.0 - missed).clamp(0.0, 1.0);
            moved = moved.max((k - kept[p]).abs() * rows[p]);
            kept[p] = k;
        }
        if moved < 0.5 {
            break;
        }
    }

    let count = |i: usize, share: f64| if whole[i] { rows[i].round() as u64 } else { (share * rows[i]).round() as u64 };
    let mut tables: Vec<TableEstimate> = stats
        .tables
        .iter()
        .enumerate()
        .map(|(i, t)| TableEstimate { table: t.name.clone(), rows: rows[i].round() as u64, own: (!own_unknown[i]).then(|| count(i, own[i])), kept: count(i, kept[i]), whole: whole[i], rule: labels[i].clone() })
        .collect();
    let total: u64 = tables.iter().map(|t| t.kept).sum();

    // A key followed down without an index on its columns scans its child once a batch.
    let mut scanned = 0.0;
    for &(c, p, k) in &keys {
        if k.indexed || !comes_with[c].contains(&p) || subject[p] <= 0.0 {
            continue;
        }
        let batches = (subject[p] * rows[p] / limits.batch.max(1) as f64).ceil();
        scanned += batches * rows[c];
        let per = rows[c] / SCANNED_PER_S;
        let limit = if per > limits.statement_s as f64 { format!(", each likely past the {} s a statement may take", limits.statement_s) } else { String::new() };
        warnings.push(format!(
            "{} has no index on ({}), which the subset follows down from {}: each of about {batches} batches scans its {} rows{limit}. Index those columns",
            k.child,
            k.columns.join(", "),
            k.parent,
            rows[c].round()
        ));
    }
    let never: Vec<&str> = stats.tables.iter().filter(|t| !t.analyzed && t.rows > 0.0).map(|t| t.name.as_str()).collect();
    if !never.is_empty() {
        warnings.push(format!("never analyzed, so their rows are the activity statistics' count: {} (ANALYZE them for a better estimate)", never.join(", ")));
    }
    let seconds = (total as f64 / ROWS_PER_S + scanned / SCANNED_PER_S).ceil() as u64;
    tables.sort_by(|a, b| b.kept.cmp(&a.kept).then_with(|| a.table.cmp(&b.table)));
    Ok(Estimate {
        tables,
        total,
        max_rows: limits.max_rows,
        of_cap: if limits.max_rows == 0 { 0.0 } else { total as f64 / limits.max_rows as f64 },
        seconds,
        deadline_s: limits.deadline_s,
        over_cap: total > limits.max_rows,
        over_deadline: seconds > limits.deadline_s,
        estimated: true,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Down to children from the rows kept for their own sake, up from every kept row (a
    /// parent's rows reached as evenly spread references reach them), a `where` the planner
    /// couldn't estimate counted whole, and an unindexed key followed down warned of.
    #[test]
    fn a_subset_is_estimated_down_its_children_and_up_its_keys() {
        let table = |name: &str, rows: f64| Table { name: name.into(), rows, analyzed: true, ..Default::default() };
        let key = |child: &str, parent: &str, indexed: bool| Key { child: child.into(), parent: parent.into(), columns: vec!["k".into()], indexed, ..Default::default() };
        let mut orders = table("public.orders", 20_000.0);
        orders.r#where = Some(Ok(2_000.0));
        let stats = Stats {
            tables: vec![table("public.customers", 2_000.0), orders, table("public.items", 60_000.0), table("public.notes", 100.0), table("public.log", 500.0)],
            keys: vec![key("public.orders", "public.customers", true), key("public.items", "public.orders", false)],
            limits: Some(Limits { max_rows: 9_000, deadline_s: 900, statement_s: 60, batch: 1_000 }),
        };
        let rules: SubsetRule = serde_json::from_value(serde_json::json!({
            "percent": 10, "tables": { "public.orders": "where placed > now()", "public.notes": "all", "public.log": "where broken" },
            "children": { "public.items": ["public.orders"] }
        }))
        .unwrap();
        let e = estimate(&stats, &rules).unwrap();
        let t = |n: &str| e.tables.iter().find(|t| t.table == n).unwrap().clone();
        assert_eq!((t("public.orders").own, t("public.orders").kept), (Some(2_000), 2_000));
        assert_eq!((t("public.items").own, t("public.items").kept, t("public.items").rule.as_str()), (Some(0), 6_000, "children"));
        // 10% of customers (200), and those 2,000 orders reach about 1 − (1 − 1/2000)^2000 ≈ 63% more.
        let c = t("public.customers").kept;
        assert!((1_300..1_400).contains(&c), "{c} customers");
        assert!(t("public.notes").whole && !t("public.orders").whole);
        assert_eq!((t("public.log").own, t("public.log").kept), (None, 500));
        assert_eq!(e.total, 2_000 + 6_000 + c + 100 + 500);
        assert!(e.over_cap && !e.over_deadline, "{e:?}");
        assert!(e.warnings.iter().any(|w| w.starts_with("public.log's where couldn't be estimated")), "{:?}", e.warnings);
        assert!(e.warnings.iter().any(|w| w.starts_with("public.items has no index on (k)") && w.contains("about 2 batches")), "{:?}", e.warnings);
        let bad: SubsetRule = serde_json::from_value(serde_json::json!({ "children": { "public.customers": ["public.items"] } })).unwrap();
        assert!(estimate(&stats, &bad).unwrap_err().contains("no foreign key of public.customers's references it"));
    }
}
