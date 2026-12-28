//! The cluster-wide catalogs (pg_authid, pg_auth_members, pg_db_role_setting, pg_shdescription
//! and the ACLs of databases, tablespaces and parameters). Every database keeps a copy in its
//! own catalog, stamped with the version of the shared state it holds; the engine keeps the
//! authoritative copy and brings the others up to date when one of them changes it.

use super::acl::{AuthMember, ObjAcl};
use super::{Catalog, Role, RoleSetting};
use crate::error::{Error, Result, code};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// pg_database, pg_tablespace and pg_parameter_acl: the shared classes `acls` keys.
const SHARED_CLASSES: [u32; 3] = [1262, 1213, 6243];
/// pg_default and pg_global.
const TABLESPACES: [u32; 2] = [1663, 1664];

/// CREATE TABLESPACE: a pg_tablespace row (pg_default and pg_global are built in).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Tablespace {
    pub oid: u32,
    pub name: String,
    pub owner: u32,
    /// spcoptions, as `name=value` (None: NULL).
    pub options: Option<Vec<String>>,
    /// LOCATION; empty for one made in place (`pg_tblspc/<oid>`).
    pub location: String,
}

/// A pg_subscription_rel row (a database's own catalog: the relation is that database's).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SubRel {
    pub relid: u32,
    /// srsubstate: 'i' init, 'd' data copy, 'f' finished copy, 's' synchronized, 'r' ready.
    pub state: char,
    /// srsublsn (0: NULL).
    pub lsn: u64,
}

/// CREATE SUBSCRIPTION: a pg_subscription row (its database's, in the shared catalog).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Subscription {
    pub oid: u32,
    pub dbid: u32,
    /// subskiplsn (0: none).
    pub skiplsn: u64,
    pub name: String,
    pub owner: u32,
    pub enabled: bool,
    pub binary: bool,
    /// substream: 'f' off, 't' on, 'p' parallel.
    pub stream: char,
    /// subtwophasestate: 'd' disabled, 'p' pending, 'e' enabled.
    pub twophase: char,
    pub disable_on_err: bool,
    pub password_required: bool,
    pub run_as_owner: bool,
    pub failover: bool,
    pub conninfo: String,
    pub slot_name: Option<String>,
    pub synccommit: String,
    pub publications: Vec<String>,
    pub origin: String,
}

/// What ALTER DATABASE gave a database (pg_database's datdba, datistemplate, datallowconn,
/// datconnlimit), changed with the transaction as a role is; None: as CREATE DATABASE left it, which
/// the cluster's registry has.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct DatabaseAttrs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<u32>,
    /// Whose it was before `owner` was set: CREATE DATABASE's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_owner: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_template: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_connections: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conn_limit: Option<i32>,
}

impl DatabaseAttrs {
    /// `SharedCatalog::merge` of one database's: each by itself.
    fn merge(base: &DatabaseAttrs, mine: &DatabaseAttrs, theirs: &DatabaseAttrs) -> Option<DatabaseAttrs> {
        fn one<T: PartialEq + Copy>(b: Option<T>, m: Option<T>, t: Option<T>) -> Option<Option<T>> {
            match (m == b, t == b || t == m) {
                (true, _) => Some(t),
                (_, true) => Some(m),
                _ => None,
            }
        }
        Some(DatabaseAttrs {
            owner: one(base.owner, mine.owner, theirs.owner)?,
            first_owner: theirs.first_owner.or(mine.first_owner),
            is_template: one(base.is_template, mine.is_template, theirs.is_template)?,
            allow_connections: one(base.allow_connections, mine.allow_connections, theirs.allow_connections)?,
            conn_limit: one(base.conn_limit, mine.conn_limit, theirs.conn_limit)?,
        })
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SharedCatalog {
    pub roles: BTreeMap<u32, Role>,
    pub members: Vec<AuthMember>,
    pub role_settings: Vec<RoleSetting>,
    pub acls: Vec<ObjAcl>,
    /// Comments on roles, databases and tablespaces.
    pub comments: Vec<(u32, i32, String)>,
    /// pg_parameter_acl's (oid, name).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parameters: Vec<(u32, String)>,
    /// CREATE TABLESPACE tablespaces.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tablespaces: BTreeMap<u32, Tablespace>,
    /// Every database's subscriptions.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub subscriptions: BTreeMap<u32, Subscription>,
    /// What ALTER DATABASE gave databases, by oid.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub databases: BTreeMap<u32, DatabaseAttrs>,
}

impl SharedCatalog {
    /// The shared part of `c`; `databases` are the cluster's database oids.
    pub fn extract(c: &Catalog, databases: &BTreeSet<u32>) -> SharedCatalog {
        // (The shared objects' comments, looked up by object: every commit of DDL reads
        // them, and a scan of every comment made that O(catalog).)
        let ids: BTreeSet<u32> = (c.roles.keys().chain(databases).chain(&TABLESPACES))
            .chain(c.tablespaces.keys())
            .copied()
            .collect();
        let comments: Vec<(u32, i32, String)> = (ids.iter())
            .flat_map(|o| c.comments_of(*o).iter().map(move |(s, _, t)| (*o, *s, t.clone())))
            .collect();
        SharedCatalog {
            roles: (*c.roles).clone(),
            members: (*c.members).clone(),
            role_settings: c.role_settings.clone(),
            acls: c
                .acls
                .iter()
                .filter(|a| SHARED_CLASSES.contains(&a.class))
                .cloned()
                .collect(),
            comments,
            parameters: c.parameters.clone(),
            tablespaces: c.tablespaces.clone(),
            subscriptions: c.subscriptions.clone(),
            databases: c.databases.clone(),
        }
    }

    /// Replace the shared part of `c` with this one, stamped as `version`.
    pub fn apply(&self, c: &mut Catalog, databases: &BTreeSet<u32>, version: u64) {
        let ids: BTreeSet<u32> = (c.roles.keys().chain(c.tablespaces.keys()))
            .chain(self.roles.keys())
            .chain(databases)
            .chain(&TABLESPACES)
            .chain(self.tablespaces.keys())
            .copied()
            .collect();
        // The shared objects' comments as this copy has them (those that differ set again).
        for o in ids {
            let want: Vec<(i32, String)> =
                (self.comments.iter()).filter(|x| x.0 == o).map(|x| (x.1, x.2.clone())).collect();
            let same = {
                let have = c.comments_of(o);
                have.len() == want.len() && have.iter().zip(&want).all(|(h, w)| h.0 == w.0 && h.2 == w.1)
            };
            if !same {
                c.drop_comments(o);
                for (s, t) in want {
                    c.set_comment(o, s, t);
                }
            }
        }
        c.acls.retain(|a| !SHARED_CLASSES.contains(&a.class));
        c.acls.extend(self.acls.iter().cloned());
        // (What is as it was stays one with the other copies'.)
        if *c.roles != self.roles {
            c.roles = self.roles.clone().into();
        }
        if *c.members != self.members {
            c.members = self.members.clone().into();
        }
        c.role_settings = self.role_settings.clone();
        c.parameters = self.parameters.clone();
        c.tablespaces = self.tablespaces.clone();
        c.subscriptions = self.subscriptions.clone();
        c.databases = self.databases.clone();
        c.shared_stamp = (version, self.hash());
    }

    /// Whether `b` holds of the cluster-wide catalogs what `a`, which it was made from, does: what a
    /// transaction that changed no role has to ask at each of its statements that others' DDL comes before.
    pub fn alike(a: &Catalog, b: &Catalog) -> bool {
        fn acls(c: &Catalog) -> impl Iterator<Item = &ObjAcl> {
            c.acls.iter().filter(|a| SHARED_CLASSES.contains(&a.class))
        }
        a.members == b.members
            && a.role_settings == b.role_settings
            && a.parameters == b.parameters
            && a.tablespaces == b.tablespaces
            && a.subscriptions == b.subscriptions
            && a.databases == b.databases
            && a.roles == b.roles
            && (a.acls.is(&b.acls) || acls(a).eq(acls(b)))
            && !super::persist::changed_record_keys_of(a, b, &[super::persist::COMMENTS_TAG]).iter().any(|(_, o)| {
                TABLESPACES.contains(o) || [a, b].iter().any(|c| c.roles.contains_key(o) || c.tablespaces.contains_key(o))
            })
    }

    /// What `mine` changed since `base`, applied to `theirs`, a newer version that others committed:
    /// every check of two transactions' changes of the cluster-wide catalogs. A commit makes them, and a
    /// transaction whose catalog moves on (`catmerge`): its commit then finds nothing new and asks nobody.
    /// (What is wrong in `theirs` already, from before a check was made, is nobody's error now.)
    pub fn merged(base: &SharedCatalog, mine: &SharedCatalog, theirs: &SharedCatalog) -> Result<SharedCatalog> {
        let apart = Self::given_away(base, mine, theirs);
        let (base, mine, theirs) = apart.as_ref().map_or((base, mine, theirs), |[b, m, t]| (b, m, t));
        let m = Self::merge(base, mine, theirs)
            .filter(|m| !m.dangling(theirs))
            .ok_or_else(|| Error::new(code::SERIALIZATION_FAILURE, "could not serialize access due to concurrent update"))?;
        /// A key of `m` that more of its entries have than one, and than of `was`.
        fn twice<K: Ord>(m: impl Iterator<Item = K>, was: impl Iterator<Item = K>) -> Option<K> {
            let mut count: BTreeMap<K, (usize, usize)> = BTreeMap::new();
            m.for_each(|k| count.entry(k).or_default().0 += 1);
            was.for_each(|k| count.entry(k).or_default().1 += 1);
            count.into_iter().find(|(_, (m, was))| *m > 1 && m > was).map(|x| x.0)
        }
        let taken = |index: &str, key: String| {
            Err(Error::new(code::UNIQUE_VIOLATION, format!("duplicate key value violates unique constraint \"{index}\""))
                .detail(format!("Key {key} already exists.")))
        };
        let names = |s: &'_ SharedCatalog| s.roles.values().map(|r| r.name.clone()).collect::<Vec<_>>();
        if let Some(n) = twice(names(&m).into_iter(), names(theirs).into_iter()) {
            return taken("pg_authid_rolname_index", format!("(rolname)=({n})"));
        }
        let of = |s: &SharedCatalog| s.members.iter().map(|m| (m.role, m.member, m.grantor)).collect::<Vec<_>>();
        if let Some((r, x, g)) = twice(of(&m).into_iter(), of(theirs).into_iter()) {
            return taken("pg_auth_members_role_member_index", format!("(roleid, member, grantor)=({r}, {x}, {g})"));
        }
        let of = |s: &SharedCatalog| s.parameters.iter().map(|p| p.1.clone()).collect::<Vec<_>>();
        if let Some(n) = twice(of(&m).into_iter(), of(theirs).into_iter()) {
            return taken("pg_parameter_acl_parname_index", format!("(parname)=({n})"));
        }
        let of = |s: &SharedCatalog| s.tablespaces.values().map(|t| t.name.clone()).collect::<Vec<_>>();
        if let Some(n) = twice(of(&m).into_iter(), of(theirs).into_iter()) {
            return taken("pg_tablespace_spcname_index", format!("(spcname)=({n})"));
        }
        let of = |s: &SharedCatalog| s.subscriptions.values().map(|x| (x.dbid, x.name.clone())).collect::<Vec<_>>();
        if let Some((d, n)) = twice(of(&m).into_iter(), of(theirs).into_iter()) {
            return taken("pg_subscription_subname_index", format!("(subdbid, subname)=({d}, {n})"));
        }
        Ok(m)
    }

    /// The owner of a database or a tablespace on each of three sides of a merge (`f`: its own there), None: not to be told.
    pub fn owners_of(class: u32, oid: u32, sides: [(&BTreeMap<u32, DatabaseAttrs>, &BTreeMap<u32, Tablespace>); 3]) -> Option<[u32; 3]> {
        let of = |f: &dyn Fn(&(&BTreeMap<u32, DatabaseAttrs>, &BTreeMap<u32, Tablespace>)) -> Option<u32>| Some([f(&sides[0])?, f(&sides[1])?, f(&sides[2])?]);
        match class {
            1262 => {
                // (Not set on one side: as CREATE DATABASE left it, which only the side that set it knows.)
                let first = sides.iter().find_map(|s| s.0.get(&oid)?.first_owner);
                of(&|s| s.0.get(&oid).and_then(|d| d.owner).or(first))
            }
            1213 => of(&|s| s.1.get(&oid).map(|t| t.owner)),
            _ => None,
        }
    }

    /// `catmerge::given_away` of what is cluster-wide, which another database's transactions change too.
    fn given_away(base: &SharedCatalog, mine: &SharedCatalog, theirs: &SharedCatalog) -> Option<[SharedCatalog; 3]> {
        let mut sides: Option<[SharedCatalog; 3]> = None;
        let all: BTreeSet<(u32, u32)> = [base, mine, theirs].iter().flat_map(|s| s.acls.iter().map(|a| (a.class, a.oid))).collect();
        for (class, oid) in all {
            let Some(owners) = Self::owners_of(class, oid, [base, mine, theirs].map(|s| (&s.databases, &s.tablespaces))) else { continue };
            let [b, m, t] = owners;
            if b == m && b == t {
                continue;
            }
            let to = if m != b { m } else { t };
            for (side, from) in sides.get_or_insert_with(|| [base.clone(), mine.clone(), theirs.clone()]).iter_mut().zip(owners) {
                for a in side.acls.iter_mut().filter(|a| a.class == class && a.oid == oid) {
                    a.acl = super::acl::new_owner_acl(&a.acl, from, to);
                }
            }
        }
        sides
    }

    /// Whether something is left to a role that isn't there, an owner's or a grantee's: the other side
    /// dropped it, or it was dropped while this one was prepared and the server started again (then
    /// neither has it). Not what is so in `theirs` already.
    fn dangling(&self, theirs: &SharedCatalog) -> bool {
        let lost = |s: &SharedCatalog| {
            let mut n: BTreeMap<u32, usize> = BTreeMap::new();
            s.roles_named().filter(|r| *r != 0 && !s.roles.contains_key(r)).for_each(|r| *n.entry(r).or_default() += 1);
            n
        };
        // (The locks on roles keep the two apart (`sharedlocks`): this is what stays if they don't.)
        let was = lost(theirs);
        lost(self).iter().any(|(r, n)| was.get(r).is_none_or(|w| n > w))
    }

    /// The roles its entries refer to.
    fn roles_named(&self) -> impl Iterator<Item = u32> {
        (self.members.iter().flat_map(|m| [m.role, m.member, m.grantor]))
            .chain(self.role_settings.iter().map(|s| s.role))
            .chain(self.acls.iter().flat_map(|a| a.acl.iter().flat_map(|i| [i.grantee, i.grantor])))
            .chain(self.tablespaces.values().map(|t| t.owner))
            .chain(self.subscriptions.values().map(|x| x.owner))
            .chain(self.databases.values().filter_map(|d| d.owner))
    }

    /// Three-way merge: what `mine` changed since `base`, applied to `theirs` (a newer version
    /// another transaction committed). None when both changed the same thing.
    fn merge(
        base: &SharedCatalog,
        mine: &SharedCatalog,
        theirs: &SharedCatalog,
    ) -> Option<SharedCatalog> {
        fn entries<V>(m: &BTreeMap<u32, V>) -> Vec<(u32, &V)> {
            m.iter().map(|(k, v)| (*k, v)).collect()
        }
        fn merge_map<V: Clone + PartialEq>(base: &BTreeMap<u32, V>, mine: &BTreeMap<u32, V>, theirs: &BTreeMap<u32, V>) -> Option<BTreeMap<u32, V>> {
            Some(merge_keyed(entries(base), entries(mine), entries(theirs))?.into_iter().map(|(k, v)| (k, v.clone())).collect())
        }
        let roles = merge_map(&base.roles, &mine.roles, &theirs.roles)?;
        let members = merge_list(&base.members, &mine.members, &theirs.members, |m| m.oid)?;
        let role_settings = merge_list(
            &base.role_settings,
            &mine.role_settings,
            &theirs.role_settings,
            |r| (r.role, r.database.clone()),
        )?;
        let acls = merge_list(&base.acls, &mine.acls, &theirs.acls, |a| {
            (a.class, a.oid, a.sub)
        })?;
        let mut comments = merge_list(&base.comments, &mine.comments, &theirs.comments, |c| {
            (c.0, c.1)
        })?;
        comments.sort_by_key(|x| (x.0, x.1));
        let parameters = merge_list(
            &base.parameters,
            &mine.parameters,
            &theirs.parameters,
            |p| p.0,
        )?;
        let tablespaces = merge_map(&base.tablespaces, &mine.tablespaces, &theirs.tablespaces)?;
        let subscriptions = merge_map(&base.subscriptions, &mine.subscriptions, &theirs.subscriptions)?;
        let mut databases = BTreeMap::new();
        let all: BTreeSet<u32> = base.databases.keys().chain(mine.databases.keys()).chain(theirs.databases.keys()).copied().collect();
        for oid in all {
            let of = |s: &SharedCatalog| s.databases.get(&oid).cloned().unwrap_or_default();
            // (Dropped by the other: gone.)
            if base.databases.contains_key(&oid) && !theirs.databases.contains_key(&oid) {
                continue;
            }
            databases.insert(oid, DatabaseAttrs::merge(&of(base), &of(mine), &of(theirs))?);
        }
        Some(SharedCatalog {
            databases,
            roles,
            members,
            role_settings,
            acls,
            comments,
            parameters,
            tablespaces,
            subscriptions,
        })
    }

    /// FNV-1a of the serialised form: whether a transaction changed its copy.
    pub fn hash(&self) -> u64 {
        let bytes = serde_json::to_vec(self).unwrap_or_default();
        bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
            (h ^ *b as u64).wrapping_mul(0x0100_0000_01b3)
        })
    }
}

/// `merge` of keyed entries, in `theirs`'s order with what only `mine` added after it.
fn merge_keyed<'a, K: Ord + Clone, V: PartialEq>(base: Vec<(K, &'a V)>, mine: Vec<(K, &'a V)>, theirs: Vec<(K, &'a V)>) -> Option<Vec<(K, &'a V)>> {
    let of = |l: &[(K, &'a V)]| l.iter().map(|(k, v)| (k.clone(), *v)).collect::<BTreeMap<K, &'a V>>();
    let (b, m, t) = (of(&base), of(&mine), of(&theirs));
    let added = mine.iter().filter(|x| !t.contains_key(&x.0));
    let mut out = Vec::new();
    for (k, _) in theirs.iter().chain(added) {
        let (b, m, t) = (b.get(k), m.get(k), t.get(k));
        let v = if m == b {
            t
        } else if t == b || t == m {
            m
        } else {
            return None;
        };
        out.extend(v.map(|v| (k.clone(), *v)));
    }
    Some(out)
}

fn merge_list<K: Ord + Clone, V: Clone + PartialEq>(base: &[V], mine: &[V], theirs: &[V], key: impl Fn(&V) -> K) -> Option<Vec<V>> {
    let pairs = |l| -> Vec<(K, &V)> { <[V]>::iter(l).map(|v| (key(v), v)).collect() };
    Some(merge_keyed(pairs(base), pairs(mine), pairs(theirs))?.into_iter().map(|x| x.1.clone()).collect())
}

/// The cluster's oid counter (Postgres's is cluster-wide too, so databases, roles and every
/// database's objects never share an oid). `persist` durably records how far it may go before
/// asking again.
pub struct OidGen {
    state: Mutex<(u32, u32)>,
    /// Reserves the oids below its argument on disk; whether it could.
    persist: Box<dyn Fn(u32) -> bool + Send + Sync>,
}

impl std::fmt::Debug for OidGen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidGen")
            .field("next", &self.state.lock().0)
            .finish()
    }
}

impl OidGen {
    pub fn new(next: u32, persist: impl Fn(u32) -> bool + Send + Sync + 'static) -> OidGen {
        OidGen {
            state: Mutex::new((next, next)),
            persist: Box::new(persist),
        }
    }

    /// `n` consecutive oids, the first at least `floor`. An oid is never handed out twice, also
    /// after its object was dropped: stored definitions name what they use by oid
    /// (`binder::decisions`). So the counter doesn't start again at its end, as PostgreSQL's
    /// does: a cluster that has used 2^32 oids makes no more objects. A reservation that couldn't
    /// be written is tried again at the next call (meanwhile a database's own `next_oid`, stored
    /// with its objects, keeps the counter past them).
    pub fn take(&self, floor: u32, n: u32) -> u32 {
        let mut s = self.state.lock();
        let o = s.0.max(floor);
        let next = o.checked_add(n).filter(|n| *n < u32::MAX - 1024).expect("the cluster's object identifiers are used up");
        s.0 = next;
        if next > s.1 && (self.persist)(next + 1024) {
            s.1 = next + 1024;
        }
        o
    }

    /// The next oid to hand out.
    pub fn peek(&self) -> u32 {
        self.state.lock().0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A transaction prepared before a restart by a build without locks on roles, which refers to a role
    /// that was dropped since: neither side's catalogs have the role, and it is refused all the same.
    /// What is lost in the committed catalog already refuses nobody.
    #[test]
    fn a_reference_to_a_role_nobody_has_is_refused() {
        let start = Catalog::bootstrap("postgres");
        let base = SharedCatalog::extract(&start, &BTreeSet::new());
        let member = |role, member| AuthMember { oid: 90_000, role, member, grantor: 10, admin: false, inherit: true, set: true };
        let acl = |class, oid| ObjAcl { class, oid, sub: 0, acl: vec![super::super::acl::AclItem { grantee: 80_000, grantor: 10, privs: 1, goptions: 0 }] };
        let made: [&dyn Fn(&mut SharedCatalog); 6] = [
            &|s| s.members.push(member(80_000, 10)),
            &|s| s.members.push(member(10, 80_000)),
            &|s| s.role_settings.push(RoleSetting { role: 80_000, database: None, settings: Vec::new() }),
            &|s| s.acls.push(acl(1262, 5)),
            &|s| s.acls.push(acl(6243, 90_001)),
            &|s| _ = s.databases.insert(5, DatabaseAttrs { owner: Some(80_000), ..Default::default() }),
        ];
        for (i, make) in made.iter().enumerate() {
            let mut mine = base.clone();
            make(&mut mine);
            assert!(SharedCatalog::merged(&base, &mine, &base).is_err(), "reference {i}");
            // (Theirs has it already: another change of ours goes on.)
            let mut other = mine.clone();
            other.comments.push((10, 0, "ours".into()));
            assert!(SharedCatalog::merged(&mine, &other, &mine).is_ok(), "reference {i}, lost before");
        }
        // What an older build recorded twice is no reason to refuse either; a third one is.
        let mut twice = base.clone();
        twice.members.extend([member(10, 10), AuthMember { oid: 90_002, ..member(10, 10) }]);
        twice.parameters.extend([(90_003, "x".to_string()), (90_004, "x".to_string())]);
        let mut other = twice.clone();
        other.comments.push((10, 0, "ours".into()));
        assert!(SharedCatalog::merged(&twice, &other, &twice).is_ok());
        other.members.push(AuthMember { oid: 90_005, ..member(10, 10) });
        assert_eq!(SharedCatalog::merged(&twice, &other, &twice).unwrap_err().code, code::UNIQUE_VIOLATION);
    }

    /// `alike` sees a change of each of the cluster-wide catalogs, and none in a database's own.
    #[test]
    fn any_change_of_a_cluster_wide_catalog_is_one() {
        let start = Catalog::bootstrap("postgres");
        let acl = |class| ObjAcl { class, oid: 5, sub: 0, acl: Vec::new() };
        let role = start.roles.values().next().unwrap().clone();
        let changes: [&dyn Fn(&mut Catalog); 11] = [
            &|c| _ = c.roles.insert(80_000, Role { oid: 80_000, name: "r".into(), ..role.clone() }),
            &|c| c.members.push(AuthMember { oid: 90_000, role: 10, member: 10, grantor: 10, admin: false, inherit: true, set: true }),
            &|c| c.role_settings.push(RoleSetting { role: 10, database: None, settings: Vec::new() }),
            &|c| c.parameters.push((90_001, "x".into())),
            &|c| c.acls.push(acl(1262)),
            &|c| c.acls.push(acl(1213)),
            &|c| c.acls.push(acl(6243)),
            &|c| _ = c.databases.insert(5, DatabaseAttrs { owner: Some(10), ..Default::default() }),
            &|c| c.set_comment(10, 0, "a role's".into()),
            &|c| c.set_comment(1663, 0, "a tablespace's".into()),
            &|c| _ = c.roles.get_mut(&10).map(|r| r.login = !r.login),
        ];
        for (i, change) in changes.iter().enumerate() {
            let mut c = start.clone();
            change(&mut c);
            assert!(!SharedCatalog::alike(&start, &c), "change {i}");
        }
        let mut c = start.clone();
        c.acls.push(acl(1259));
        c.set_comment(90_000, 0, "a table's".into());
        assert!(SharedCatalog::alike(&start, &c));
    }

    #[test]
    fn an_oid_is_handed_out_once() {
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
        let (disk, broken) = (std::sync::Arc::new(AtomicU32::new(0)), std::sync::Arc::new(AtomicBool::new(false)));
        let (d, b) = (disk.clone(), broken.clone());
        let g = OidGen::new(20_000, move |n| {
            let ok = !b.load(SeqCst);
            if ok {
                d.store(n, SeqCst);
            }
            ok
        });
        assert_eq!(g.take(0, 3), 20_000);
        assert!(disk.load(SeqCst) >= 20_003, "reserved before it is used");
        // A reservation that fails is made at the next call.
        broken.store(true, SeqCst);
        assert_eq!(g.take(30_000, 1), 30_000);
        assert!(disk.load(SeqCst) < 30_000);
        broken.store(false, SeqCst);
        assert_eq!(g.take(0, 1), 30_001);
        assert!(disk.load(SeqCst) > 30_001);
        // At the end there is no first oid again.
        let end = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| g.take(u32::MAX - 10, 20)));
        assert!(end.is_err());
        assert_eq!(g.take(0, 1), 30_002);
    }
}
