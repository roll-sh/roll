//! A table's partitioning, bound: its expression over the table's row, and the keys of its values.

use super::*;
use crate::catalog;
use crate::partitions::{By as Method, Chosen, Function, How, Placed, end};
use mysql_types::{Kind, cast};
use std::sync::LazyLock;

fn error(code: u16, message: impl Into<String>) -> Fail {
    Error::new(code, message).into()
}

fn repeated() -> Fail {
    error(1495, "Multiple definition of same constant in list partitioning")
}

impl Binder<'_> {
    /// How a table is divided. It is bound once for as long as its definition is known: nothing of a
    /// session changes it.
    pub(super) fn placed(&mut self, table: &Arc<catalog::Table>) -> Bound<Option<Arc<Placed>>> {
        let Some(p) = &table.partitioning else { return Ok(None) };
        if let Some(b) = p.bound.0.get() {
            return Ok(Some(b.clone()));
        }
        // What it becomes is everybody's, so it is made with nobody's settings.
        static NOBODYS: LazyLock<Env> = LazyLock::new(Env::default);
        let env = (self.settings.env, self.types.env);
        (self.settings.env, self.types.env) = (&NOBODYS, &NOBODYS);
        self.blocks.push(Block::default());
        let bound = self.add_table(table, table.name.clone(), None).and_then(|_| {
            let sub = p.sub.as_ref().map(|s| self.dividing(table, s, &[], p.partitions[0].parts.len())).transpose()?;
            let main = self.dividing(table, &p.by, &p.partitions, p.partitions.len())?;
            Ok(Placed { main, sub, ids: p.partitions.iter().map(|p| p.parts.iter().map(|p| p.id).collect()).collect() })
        });
        self.blocks.pop();
        (self.settings.env, self.types.env) = env;
        let bound = Arc::new(bound?);
        Ok(Some(p.bound.0.get_or_init(|| bound).clone()))
    }

    fn dividing(&mut self, t: &catalog::Table, by: &Method, partitions: &[crate::partitions::Partition], count: usize) -> Bound<Function> {
        let (args, alone) = match by {
            Method::Hash { expr, .. } | Method::Range(expr) | Method::List(expr) => (vec![self.kept(expr, "partition function")?], true),
            Method::Key { columns, .. } if columns.is_empty() => {
                let key = Some(t.clustered()).filter(|i| i.kind != catalog::IndexKind::Hidden);
                let names = key.into_iter().flat_map(|i| t.parts(i)).filter_map(|p| t.column_by_id(p.column)).map(|c| c.name.clone());
                (self.columns_named(t, &names.collect::<Vec<_>>())?, false)
            }
            Method::Key { columns, .. } | Method::RangeColumns(columns) | Method::ListColumns(columns) => (self.columns_named(t, columns)?, false),
        };
        if args.is_empty() {
            return Err(error(1488, "Field in list of fields for partition function not found in table"));
        }
        let name = |e: &Expr| match e.kind {
            ExprKind::Slot(n) => Some(t.columns[n].name.clone()),
            _ => None,
        };
        for a in &args {
            let ty = &a.ty;
            let not_allowed = |n: String| error(1659, format!("Field '{n}' is of a not allowed type for this type of partitioning"));
            let days = matches!(ty.kind, Kind::Date | Kind::DateTime);
            match (by, name(a)) {
                (Method::Key { .. }, _) if ty.is_blob() || matches!(ty.kind, Kind::Json | Kind::Geometry) => return Err(error(1502, "A BLOB field is not allowed in partition function")),
                (Method::Key { .. }, _) => {}
                _ if ty.is_integer() && (!matches!(ty.kind, Kind::Bit | Kind::Enum | Kind::Set) || alone && ty.kind == Kind::Bit) => {}
                (_, Some(_)) if !alone && (days || ty.is_string() && !ty.is_blob()) => {}
                (_, Some(n)) => return Err(not_allowed(n)),
                (_, None) => return Err(error(1491, "The PARTITION function returns the wrong type")),
            }
        }
        let types: Vec<Type> = args.iter().map(|a| a.ty.clone()).collect();
        let mut env = Env::default();
        let mut keys = Vec::new();
        for (at, values) in partitions.iter().enumerate().flat_map(|(n, p)| p.values.iter().map(move |v| (n, v))) {
            let mut row = Vec::with_capacity(types.len());
            for (text, ty) in values.iter().zip(&types) {
                row.push(match text.as_str() {
                    "MAXVALUE" => None,
                    text => {
                        // The catalog's texts are UTF-8, whatever a session's are.
                        let text = if text.starts_with('\'') { &format!("_utf8mb4{text}") } else { text };
                        let e = self.kept(text, "partition function")?;
                        let ExprKind::Const(v) = &e.kind else { return Err(error(1033, "Incorrect information in the catalog: a partition's value")) };
                        if alone && ty.unsigned && matches!(v, Value::Int(n) if *n < 0) {
                            return Err(error(1563, "Partition constant is out of partition function domain"));
                        }
                        Some(if alone { v.clone() } else { cast::store(v, &e.ty, ty, "", &mut env)? })
                    }
                });
            }
            let number = types.len() == 1 && types[0].is_integer();
            keys.push((at, end(number, &row, &types, &mut env)?));
        }
        let how = match by {
            Method::Hash { linear, .. } => How::Hash { linear: *linear, count },
            Method::Key { linear, .. } => How::Key { linear: *linear, count },
            Method::Range(_) | Method::RangeColumns(_) => {
                let ends: Vec<Vec<u8>> = keys.into_iter().map(|(_, k)| k).collect();
                if alone && ends[..ends.len().saturating_sub(1)].iter().any(|e| e[0] == 0xff) {
                    return Err(error(1481, "MAXVALUE can only be used in last partition definition"));
                }
                if ends.windows(2).any(|w| w[0] >= w[1]) {
                    return Err(error(1493, "VALUES LESS THAN value must be strictly increasing for each partition"));
                }
                How::Range(ends)
            }
            Method::List(_) | Method::ListColumns(_) => {
                let mut all = BTreeMap::new();
                for (at, k) in keys {
                    if all.insert(k, at).is_some() {
                        return Err(repeated());
                    }
                }
                How::List(all)
            }
        };
        Ok(Function { args, how })
    }

    fn columns_named(&mut self, t: &catalog::Table, names: &[String]) -> Bound<Vec<Expr>> {
        names.iter().map(|n| {
            let at = t.columns.iter().position(|c| !n.is_empty() && same_name(&c.name, n));
            let at = at.ok_or_else(|| error(1488, "Field in list of fields for partition function not found in table"))?;
            Ok(self.at((0, at)))
        }).collect()
    }

    /// A partitioned table in FROM, and the partitions the statement names.
    pub(super) fn chosen(&mut self, table: &Arc<catalog::Table>, names: &[Ident]) -> Bound<Option<Chosen>> {
        let Some(placed) = self.placed(table)? else {
            return if names.is_empty() { Ok(None) } else { Err(not_partitioned()) };
        };
        let p = table.partitioning.as_ref().expect("it was bound");
        let mut ids = Vec::new();
        for n in names {
            ids.extend(p.named(&n.name).ok_or_else(|| error(1735, format!("Unknown partition '{}' in table '{}'", n.name, table.name)))?);
        }
        Ok(Some(Chosen { placed, only: (!names.is_empty()).then(|| ids.into()) }))
    }
}

pub(super) fn not_partitioned() -> Fail {
    error(1747, "PARTITION () clause on non partitioned table")
}
