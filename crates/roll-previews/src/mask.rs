//! Postgres column masks for a preview's branch (`masking` rules for `postgres:<ref>`): the
//! columns are rewritten in the branch, once it's made or reset and before anything serves it.
//! The parent is never touched. NoSQL masks are a read policy instead (`Brancher::mask`), which
//! can't hide a key column ([`nosql_key_masks`]).

use std::collections::{BTreeMap, BTreeSet};

/// The rules a column can have.
pub const RULES: &str = "null, redact, hash, email, fixed:<value>, name, first_name, last_name, phone, address, street, city, postcode or format";

/// The rules that write something that reads like the data (`mask.sql`): a pick from a word list
/// by a keyed hash of the value, or (`phone`, `postcode`, `format`) the value's own shape with
/// every digit and letter replaced one-to-one.
pub const REALISTIC: [&str; 9] = ["name", "first_name", "last_name", "phone", "address", "street", "city", "postcode", "format"];

/// How many keys deep a rule's path inside a column's JSON goes at most.
pub const MAX_JSON_PATH: usize = 8;

/// What the word-list rules pick from: 128 first names, 128 last names, 128 towns, 64 street
/// names and 8 kinds of street, one word each.
const FIRST: &str = "Ada Adam Aiko Alba Alex Alma Amir Ana Andre Anna Anton Arjun Astrid Ben Bianca Boris Bruno Carla Carlos Chen Chloe Clara Daniel Dara David Diego Dina Elena Eli Elif Emil Emma Erik Eva Fatima Felix Finn Flora Gabriel Greta Hana Hans Hugo Ida Igor Ines Ingrid Irene Isaac Ivan Jana Jack Jamal Jane Jonas Jorge Julia Kai Karen Karl Kenji Kira Lara Lars Laura Lea Leo Lena Liam Lina Linus Lucas Lucia Luis Luna Maja Malik Mara Marco Maria Marta Max Maya Mei Mia Milan Mina Mira Nadia Naomi Nico Nina Noah Nora Olga Oliver Omar Oscar Otto Paula Pedro Petra Pia Rafael Rami Rania Rosa Ruth Sam Sara Sofia Stefan Sven Tara Theo Tomas Uma Vera Victor Viktor Wanda Yara Yuki Yusuf Zara Zoe Zoltan Nia";
const LAST: &str = "Abbott Ahmed Alvarez Andersen Baker Barros Bauer Becker Bell Berg Bianchi Blanc Brandt Brooks Bruno Castro Chen Clark Cohen Costa Cruz Dahl Diaz Dubois Egger Ekman Evans Faber Farah Ferrari Fischer Flores Fontaine Frank Garcia Gomez Graf Gray Greco Haas Hahn Hansen Hart Hayes Horvat Huber Ito Ivanov Jansen Jensen Kader Kaya Keller Khan Kim Klein Koch Kovacs Kraus Kumar Lang Larsen Leroy Li Lind Lopez Lund Maier Marin Marsh Martin Meyer Miller Molina Moreau Moretti Morris Nagy Nakamura Nilsson Novak Nowak Okafor Olsen Ortiz Park Patel Perez Peters Popov Price Quinn Ramos Reyes Ricci Rios Roberts Romano Rossi Roth Ruiz Russo Sato Schmidt Silva Singh Smit Sokolov Stein Suzuki Tanaka Thomas Torres Turner Varga Vega Vogel Wagner Walker Weber Weiss West Wolf Wong Yilmaz Young Zhang Ziegler";
const CITY: &str = "Ashford Avondale Bayview Belmont Bexley Birchwood Brookside Burnham Calder Camden Cedarville Chester Clayton Clifton Corbin Dalton Denby Dover Dunmore Eastbrook Edgewood Eldon Elmhurst Fairfield Fairview Farley Fenwick Fernhill Glenwood Granby Grantham Greenfield Hadley Halston Hartley Harwood Haven Hazelton Highgate Hillcrest Holden Hollis Kelby Kendal Kingsley Kirkwood Lakeside Langley Larkin Linden Linwood Lowell Lynton Madden Malvern Maplewood Marlow Mayfield Meadow Melrose Merton Milford Millbrook Milton Monroe Morley Newbury Newport Norwood Oakdale Oakfield Oakley Orchard Paxton Pembury Penrose Pinehurst Preston Quincy Radley Ramsey Redfield Ridgeway Riverton Rockford Rosedale Roxton Rydal Salem Sefton Selby Shelby Sherwood Somerset Stanton Stirling Stratton Sunbury Sutton Talbot Thornton Tilden Trenton Upton Vernon Walden Walton Warren Waverly Wellington Westbrook Weston Wexford Whitby Wilton Winfield Winslow Woodbury Woodside Yardley York Abbey Alton Barlow Bourne Carlton Darby Easton";
const STREET: &str = "Maple Oak Cedar Pine Elm Birch Willow Ash Chestnut Walnut Spruce Poplar Hazel Linden Laurel Juniper Meadow River Lake Hill Park Garden Orchard Forest Mill Bridge Church School Station Market Harbor Spring Summit Valley Ridge Canal Quarry Abbey Castle Chapel Manor Grange Priory Kings Queens Victoria Albert George North South East West High Main Union Liberty Franklin Lincoln Sunset Highland Prospect Cherry Rose Vine";
const WAY: &str = "Street Road Lane Avenue Way Drive Court Place";

/// How many words a list holds.
const fn words_in(list: &str) -> usize {
    let (b, mut n, mut i) = (list.as_bytes(), 1, 0);
    while i < b.len() {
        if b[i] == b' ' {
            n += 1;
        }
        i += 1;
    }
    n
}

// `mask.sql` picks by a byte of the hash, modulo these.
const _: () = assert!(words_in(FIRST) == 128 && words_in(LAST) == 128 && words_in(CITY) == 128 && words_in(STREET) == 64 && words_in(WAY) == 8);

/// A project's masking salt: what keys every rule that hashes, so the same value masks to the
/// same output in every branch of the project and nothing is found again by hashing guesses. A
/// secret: it goes into the masking statement and nowhere else (never a log, an answer, an
/// error or a `Debug`).
#[derive(Clone, PartialEq, Eq)]
pub struct Salt(String);

impl Salt {
    pub fn new(salt: impl Into<String>) -> Salt {
        Salt(salt.into())
    }

    /// The salt itself, for the masking statement only.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Salt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Salt(***)")
    }
}

/// What masking a branch runs: one statement that rewrites every masked column (one `UPDATE`
/// per table, and one more where a unique index covers a column that keeps its values' shape or
/// reads a masked path inside a column's JSON; all in one transaction, as the superuser it
/// connected as, with the triggers and rules of the tables, of their partitions and children and
/// of the tables a foreign key's `ON UPDATE` action rewrites off so none copies the old values
/// elsewhere or keeps a row from its rule, and refused where one isn't a table, or where a
/// table's constraints, indexes, partition key or defaults, or a rewritten column's domain or
/// casts, call a function no superuser owns),
/// then each table's `VACUUM FULL` (the rows as they were leave the branch's
/// files), every materialized view refreshed (none keeps the old values), and a checkpoint.
#[derive(Clone, PartialEq)]
pub struct Plan {
    pub update: String,
    pub after: Vec<String>,
}

/// Never the rewrite: it holds the salt.
impl std::fmt::Debug for Plan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plan").field("after", &self.after).finish_non_exhaustive()
    }
}

/// What a table's column is rewritten with: one rule for the column, or rules for paths inside
/// its JSON.
#[derive(Default)]
struct Rewrite {
    whole: Option<String>,
    paths: Vec<(Vec<String>, String)>,
    /// A foreign key's side: a key a rule is carried from, or a column that references one
    /// ([`carry`]). Written one-to-one whatever its own indexes say (a word-list rule writes what
    /// `format` does), so both sides map one value to the same one.
    key: bool,
    /// Always set aside, then taken back (`roll_park`): it references a key `ON UPDATE
    /// RESTRICT`, whose check reads the key's old values at once (it can't be deferred).
    aside: bool,
}

/// Each table's columns with rules, by (`schema`, `table`).
type Tables = BTreeMap<(String, String), BTreeMap<String, Rewrite>>;

/// What a foreign key's `ON UPDATE` does as its key changes (`pg_constraint.confupdtype`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub enum OnUpdate {
    #[serde(rename = "a")]
    NoAction,
    #[serde(rename = "r")]
    Restrict,
    #[serde(rename = "c")]
    Cascade,
    #[serde(rename = "n")]
    SetNull,
    #[serde(rename = "d")]
    SetDefault,
}

/// A foreign key of the branch being masked, as `pg_constraint` has it there (a partition's
/// copies of its table's left out): what [`postgres`] carries a key's rule along.
#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
pub struct ForeignKey {
    pub name: String,
    /// Its table (`schema`, `table`) and columns.
    pub table: (String, String),
    pub columns: Vec<String>,
    /// The table it references, then each table that one is a partition or child of, upward: a
    /// rule on a column of any of them rewrites the key (an `UPDATE` reaches its partitions).
    pub references: Vec<(String, String)>,
    /// The key's columns, pair by pair with `columns`.
    pub referenced: Vec<String>,
    /// Pair by pair: whether values the key's equality calls equal are always the same bytes.
    /// Not for `citext` (`PERSON1` references `Person1`), `numeric` (`1.0` and `1.00`) or a
    /// nondeterministic collation, where two spellings of one key would mask to two values.
    pub byte_equal: Vec<bool>,
    pub on_update: OnUpdate,
    /// PostgreSQL 18's `NOT ENFORCED`: nothing checks it, but its pairs are carried all the same.
    pub enforced: bool,
    /// A relation the database doesn't declare (`crate::settings::Relation`), named by `name`:
    /// carried as a key `ON UPDATE NO ACTION` that isn't enforced (no constraint to defer, nothing
    /// to write before anything else), with `byte_equal` false where its sides' types differ too.
    #[serde(default)]
    pub relation: bool,
}

/// Carries each masked key's rule to the columns that reference it (Neon's anonymized branches,
/// Tonic's consistency across tables). Where a foreign key `ON UPDATE NO ACTION` or `RESTRICT`
/// references a column with a rule for all of it (on its table, or on a table it's a partition or
/// child of), the foreign key's own column of that pair takes the same rule, over any rule of its
/// own, and so on down (a column that references that column). Under the project's salt both
/// sides of every pair then get the same output, so the keys hold and joins match. A cascade
/// (`CASCADE`, `SET NULL`, `SET DEFAULT`) is Postgres's own to carry, and a rule for a path
/// inside a key's JSON isn't carried. A relation the database doesn't declare
/// ([`ForeignKey::relation`]) is carried as a key `ON UPDATE NO ACTION`. The foreign keys it
/// carried rules along, by index into `keys`; or why it can't: a column that references two keys
/// with different rules, or a key whose equality isn't byte equality
/// ([`ForeignKey::byte_equal`]), where a referencing value equal to the key but spelled otherwise
/// would mask to another value and break the key.
fn carry(tables: &mut Tables, keys: &[ForeignKey]) -> Result<BTreeSet<usize>, String> {
    type Col = ((String, String), String);
    // Each referencing column's pairs: the foreign key, the tables its key is on (upward) and the
    // key's column.
    type Refs<'a> = BTreeMap<Col, Vec<(usize, &'a [(String, String)], &'a str, bool, String)>>;
    let mut refs: Refs = BTreeMap::new();
    for (i, fk) in keys.iter().enumerate() {
        if matches!(fk.on_update, OnUpdate::NoAction | OnUpdate::Restrict) {
            for (pair, (column, key)) in fk.columns.iter().zip(&fk.referenced).enumerate() {
                let byte_equal = fk.byte_equal.get(pair).copied().unwrap_or(false);
                let name = if fk.relation { format!("relation {}", fk.name) } else { format!("foreign key {}", fk.name) };
                refs.entry((fk.table.clone(), column.clone())).or_default().push((i, &fk.references, key, byte_equal, name));
            }
        }
    }
    // A column's rule for all of it once carried: the rule of every key it references that has
    // one (they must agree), else its own. Each column is resolved once, the keys it references
    // first, so a key carried from another key carries that rule on; in a cycle a column met
    // again stands for its own rule.
    type Resolved = Option<(String, Vec<(usize, Col)>)>;
    fn resolve(col: &Col, refs: &Refs, tables: &Tables, done: &mut BTreeMap<Col, Resolved>, open: &mut BTreeSet<Col>) -> Result<Option<String>, String> {
        let own = || tables.get(&col.0).and_then(|t| t.get(&col.1)).and_then(|r| r.whole.clone());
        if let Some(r) = done.get(col) {
            return Ok(r.as_ref().map(|(rule, _)| rule.clone()).or_else(own));
        }
        if !open.insert(col.clone()) {
            return Ok(own());
        }
        let mut carried: Resolved = None;
        for (i, references, key, byte_equal, name) in refs.get(col).into_iter().flatten() {
            let (i, references, key, byte_equal) = (*i, *references, *key, *byte_equal);
            let mut found = None;
            for t in references {
                let at = (t.clone(), key.to_string());
                if let Some(rule) = resolve(&at, refs, tables, done, open)? {
                    found = Some((rule, at));
                    break;
                }
            }
            let Some((rule, at)) = found else { continue };
            if !byte_equal {
                let ((schema, table), column) = col;
                let ((ks, kt), kc) = &at;
                return Err(format!(
                    "{schema}.{table}.{column} references {ks}.{kt}.{kc} ({name}), whose equality isn't byte equality (citext, numeric, a nondeterministic collation, or a relation between two types): a value equal to the key but spelled otherwise would mask to another value, so the mask can't keep that key. Leave {ks}.{kt}.{kc} unmasked, or mask what the key identifies instead"
                ));
            }
            match &mut carried {
                Some((was, _)) if *was != rule => {
                    let ((schema, table), column) = col;
                    return Err(format!(
                        "{schema}.{table}.{column} references keys masked by different rules ({was} and {rule}): a column takes the rule of the key it references, so give those keys one rule"
                    ));
                }
                Some((_, from)) => from.push((i, at)),
                None => carried = Some((rule, vec![(i, at)])),
            }
        }
        open.remove(col);
        let rule = carried.as_ref().map(|(rule, _)| rule.clone()).or_else(own);
        done.insert(col.clone(), carried);
        Ok(rule)
    }
    let mut done = BTreeMap::new();
    for col in refs.keys() {
        resolve(col, &refs, tables, &mut done, &mut BTreeSet::new())?;
    }
    let mut along = BTreeSet::new();
    for (((schema, table), column), carried) in done {
        let Some((rule, from)) = carried else { continue };
        let restrict = from.iter().any(|(i, _)| keys[*i].on_update == OnUpdate::Restrict);
        for (i, (at, key)) in from {
            along.insert(i);
            tables.entry(at).or_default().entry(key).or_default().key = true;
        }
        let to = tables.entry((schema, table)).or_default().entry(column).or_default();
        to.paths.clear();
        (to.key, to.aside) = (true, restrict && REALISTIC.contains(&rule.as_str()));
        to.whole = Some(rule);
    }
    Ok(along)
}

/// The tables in the order their rows are rewritten: one whose foreign key a rule was carried
/// along before the table it references, so a key `ON UPDATE RESTRICT` (checked at once, never
/// deferred) never sees a row that still holds its old value. In a cycle, by name. A relation
/// the database doesn't declare is checked by nothing, so it orders nothing.
fn write_order<'a>(tables: impl Iterator<Item = &'a (String, String)>, along: &[&ForeignKey]) -> Vec<&'a (String, String)> {
    let along: Vec<&&ForeignKey> = along.iter().filter(|fk| !fk.relation).collect();
    let mut left: Vec<&(String, String)> = tables.collect();
    let mut order = Vec::with_capacity(left.len());
    while !left.is_empty() {
        let next = left.iter().position(|t| !along.iter().any(|fk| fk.references.contains(*t) && fk.table != **t && left.contains(&&fk.table))).unwrap_or(0);
        order.push(left.remove(next));
    }
    order
}

/// A mask's column (`schema.table.column`) and, past it, the path inside the column's JSON
/// (`schema.table.column.profile.email`: as a search mask names a nested field, arrays on the way
/// walked).
pub fn split_path(path: &str) -> Option<([&str; 3], Vec<&str>)> {
    let parts: Vec<&str> = path.split('.').collect();
    if parts.len() < 3 || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    Some(([parts[0], parts[1], parts[2]], parts[3..].to_vec()))
}

/// Whether `rules` name `column` (`schema.table.column`): the column itself, or a path inside
/// its JSON.
pub fn names_column(rules: &BTreeMap<String, String>, column: &str) -> bool {
    rules.contains_key(column) || rules.range::<str, _>((std::ops::Bound::Excluded(column), std::ops::Bound::Unbounded)).next().is_some_and(|(k, _)| k.strip_prefix(column).is_some_and(|rest| rest.starts_with('.')))
}

/// The plan for `columns` (`schema.table.column` → rule, or `schema.table.column.path.in.json`
/// → rule), or why a rule can't be one. `salt` (the project's) keys every rule that hashes, so a
/// value can't be found again by hashing guesses, and the same input gives the same output in
/// every branch of the project, so joins on it match.
/// The plan's first word: it runs as the superuser it connected as, whatever the database's owner
/// set for every session (`ALTER DATABASE … SET role`, which a database's owner may do and which
/// `RESET ROLE` goes back to), with row security off (a policy that still applied would fail the
/// rewrite rather than hide rows from it), or not at all. A database that sets a role for every
/// session is refused outright: the `VACUUM FULL` after the rewrite runs in a session of its own
/// (it can't follow a `SET ROLE` in one statement), as that role, and skips a table that role
/// doesn't own, leaving the rows as they were in its files.
const SUPERUSER: &str = "SET LOCAL ROLE NONE;\nSET LOCAL row_security = off;\n\
    DO $roll$ DECLARE forced text; BEGIN \
    IF NOT (SELECT r.rolsuper FROM pg_catalog.pg_roles r WHERE r.rolname = current_user) OR NOT (SELECT r.rolsuper FROM pg_catalog.pg_roles r WHERE r.rolname = session_user) THEN \
    RAISE EXCEPTION 'masking runs only as a superuser, and this session is % as %: nothing is masked, and the preview isn''t served', session_user, current_user USING ERRCODE = 'insufficient_privilege'; END IF; \
    SELECT pg_catalog.string_agg(c, ', ' ORDER BY c) INTO forced FROM pg_catalog.pg_db_role_setting s CROSS JOIN LATERAL pg_catalog.unnest(s.setconfig) AS c \
    WHERE s.setdatabase = (SELECT d.oid FROM pg_catalog.pg_database d WHERE d.datname = pg_catalog.current_database()) \
    AND s.setrole IN (0, (SELECT r.oid FROM pg_catalog.pg_roles r WHERE r.rolname = session_user)) AND c ~* '^(role|session_authorization)='; \
    IF forced IS NOT NULL THEN RAISE EXCEPTION 'masking refuses database %: it sets % for every session (ALTER DATABASE … SET role), so the VACUUM FULL after the rewrite, a session of its own, would run as that role and not as the superuser, and could leave the rows as they were in the table''s files. Reset it: ALTER DATABASE % RESET role', \
    pg_catalog.current_database(), forced, pg_catalog.quote_ident(pg_catalog.current_database()) USING ERRCODE = 'insufficient_privilege'; END IF; END $roll$;\n";
/// From PostgreSQL 17, no event trigger fires in this transaction (see [`postgres`]).
const NO_EVENT_TRIGGERS_LOCAL: &str = "DO $roll$ BEGIN IF pg_catalog.current_setting('server_version_num')::int >= 170000 THEN PERFORM pg_catalog.set_config('event_triggers', 'off', true); END IF; END $roll$;\n";
/// Around the plan's DDL: no event trigger that isn't `ENABLE ALWAYS` fires, on every major.
const DDL_BEGINS: &str = "SET LOCAL session_replication_role = replica;\n";
/// Before the rows are rewritten: foreign keys hold again.
const DDL_ENDS: &str = "SET LOCAL session_replication_role = origin;\n";

pub fn postgres(columns: &BTreeMap<String, String>, keys: &[ForeignKey], salt: &Salt) -> Result<Plan, String> {
    let mut tables: Tables = BTreeMap::new();
    for (path, rule) in columns {
        let Some(([schema, table, column], inside)) = split_path(path) else { return Err(format!("{path:?} isn't schema.table.column")) };
        let rule = rule.trim();
        if !is_rule(rule) {
            return Err(format!("{path}: {rule:?} isn't a rule ({RULES})"));
        }
        let rewrite = tables.entry((schema.to_string(), table.to_string())).or_default().entry(column.to_string()).or_default();
        match inside.is_empty() {
            true => rewrite.whole = Some(rule.to_string()),
            false => rewrite.paths.push((inside.iter().map(|p| p.to_string()).collect(), rule.to_string())),
        }
    }
    let along: Vec<&ForeignKey> = carry(&mut tables, keys)?.into_iter().map(|i| &keys[i]).collect();
    // The salt, as each statement reads it: written once for the transaction (below), so it's in
    // the statement's text once, into a temporary table the superuser this runs as owns. Not a
    // setting: any code that runs in the session reads those, whoever it runs as, and could keep
    // it; a table only its owner reads.
    const SALT: &str = "(SELECT salt FROM pg_temp.roll_salt)";
    // A table's rewrite; what takes back the values a one-to-one rule may have written set aside
    // (`roll_park`), each with when it did (a unique index covers the column, or reads the path:
    // read from the catalog once a statement); and its columns with rules for paths inside them.
    #[derive(Default)]
    struct Sets {
        rewrite: Vec<String>,
        back: Vec<(String, String)>,
        json: Vec<String>,
    }
    let mut sets: BTreeMap<&(String, String), Sets> = BTreeMap::new();
    for (at, rewrites) in &tables {
        let rel = format!("{}::regclass", literal(&format!("{}.{}", ident(&at.0), ident(&at.1))));
        let table = sets.entry(at).or_default();
        for (column, rewrite) in rewrites {
            let c = ident(column);
            let unique = format!("(SELECT pg_temp.roll_unique({rel}, {}))", literal(column));
            // A key's side is one-to-one whatever its indexes say; one that references a key
            // `ON UPDATE RESTRICT` is always set aside first.
            let one_to_one = if rewrite.key { "true".to_string() } else { unique.clone() };
            let aside = if rewrite.aside { "true".to_string() } else { unique.clone() };
            let value = match &rewrite.whole {
                Some(rule) => match rule.as_str() {
                    "null" => "NULL".to_string(),
                    "redact" => format!("CASE WHEN {c} IS NULL THEN NULL ELSE '***' END"),
                    "hash" => format!("md5({SALT} || {c}::text)"),
                    "email" => format!("CASE WHEN {c} IS NULL THEN NULL ELSE 'user-' || left(md5({SALT} || {c}::text), 12) || '@example.invalid' END"),
                    r if REALISTIC.contains(&r) => {
                        table.back.push((aside.clone(), format!("{c} = CASE WHEN {aside} THEN pg_temp.roll_unpark({c}::text) ELSE {c} END")));
                        format!("pg_temp.roll_mask({}, {SALT}, {c}::text, {one_to_one}, {aside})", literal(r))
                    }
                    r => literal(r.strip_prefix("fixed:").unwrap_or(r)),
                },
                // The column's JSON with each path's rule applied in turn (a `json` column's goes
                // through `jsonb` and back). How each is written is the catalog's word on the
                // unique indexes and exclusion constraints that read the path (`roll_unique_path`):
                // one-to-one under one, and set aside first, then taken back, where each of the
                // column's is followed to the paths it reads.
                None => {
                    let json = format!("pg_temp.roll_json({c}, {})", literal(&format!("{}.{}.{column}", at.0, at.1)));
                    let paths: Vec<(String, String, &String)> = rewrite
                        .paths
                        .iter()
                        .map(|(inside, rule)| {
                            let parts = format!("ARRAY[{}]", inside.iter().map(|p| literal(p)).collect::<Vec<_>>().join(", "));
                            let how = format!("(SELECT pg_temp.roll_unique_path({rel}, {}, {parts}))", literal(column));
                            (parts, how, rule)
                        })
                        .collect();
                    let back = paths.iter().fold(json.clone(), |json, (parts, how, _)| format!("pg_temp.roll_unpark_json({json}, {parts}, {how})"));
                    let aside: Vec<String> = paths.iter().map(|(_, how, _)| format!("{how} = 2")).collect();
                    table.back.push((aside.join(" OR "), format!("{c} = {back}")));
                    table.json.push(column.clone());
                    paths.iter().fold(json, |json, (parts, how, rule)| format!("pg_temp.roll_mask_json({json}, {parts}, 1, {}, {SALT}, {how})", literal(rule)))
                }
            };
            table.rewrite.push(format!("{c} = {value}"));
        }
    }
    // Only the catalog's own names resolve (nothing the branch's role made can stand in for a
    // function this runs as the superuser), literals read as written, and nothing of the
    // database's own runs for the rewrite. The masked tables are main's, whose own role can write
    // functions, and every masked base and rehearsal is a branch of main:
    // - It runs as the superuser it connected as, whatever role the database sets for every
    //   session ([`SUPERUSER`]), and only on tables: a view named in a table's place would reach
    //   the table under it, whose triggers fire (refused, named, as a materialized view or a
    //   foreign table is).
    // - No trigger (an audit log's copy of OLD, a notification, one that keeps OLD's values or
    //   skips the row) of a masked table, of any of its partitions and inheritance children, or of
    //   a table whose foreign key's `ON UPDATE CASCADE`, `SET NULL` or `SET DEFAULT` the rewrite
    //   sets off (Postgres's own trigger updates that table's rows, and so on down: `roll_tree`,
    //   all of which the rewrite reaches; a trigger made on a partition is its own), runs:
    //   each one's user triggers are switched off (`ONLY` that table) and then put back exactly
    //   as they were (`ALWAYS`, `REPLICA` and disabled ones too; `session_replication_role` would
    //   let those fire).
    // - No rule of theirs (`DO ALSO` an insert of OLD's values, `DO INSTEAD NOTHING`, which would
    //   leave every row as it was) rewrites the `UPDATE`: each is disabled, then put back as it was.
    // - What Postgres itself evaluates for a row it writes (a CHECK, an index's expression, a
    //   partition key, a default or generated column, a rewritten column's domain or casts) calls
    //   no function that no superuser owns: such a table isn't masked, and the error names the
    //   object and its function (`roll_refuse_owner_code`).
    // - Should anything still run, the salt isn't in a setting it could read and keep, but in a
    //   table only the superuser reads (`roll_salt`).
    // - Every row takes its rule: each table's rewrite reached as many rows as the table holds,
    //   or masking fails (`roll_rewrite`). With no trigger or rule on, a row the `UPDATE` reaches
    //   gets the rule's value by construction, so what could still keep a real value is a row it
    //   didn't reach, and the count finds every one of those, in one read that the `VACUUM FULL`
    //   after pays for anyway (a sample would miss rows).
    //
    // No event trigger fires for the plan's DDL either (the temporary functions and table, the
    // triggers' switching, a view's refresh): each is a superuser's, but its function may be the
    // branch's role's to rewrite (one an older pg-control handed it), and it would run as the
    // superuser this runs as. From PostgreSQL 17 `event_triggers` is off for the whole plan; before
    // it, `session_replication_role = replica` (which stops event triggers not `ENABLE ALWAYS`)
    // holds around the DDL only, and is `origin` again while the rows are rewritten, so a foreign
    // key still holds against them (the rewrite is no DDL: no event trigger fires for it).
    //
    // The statement holds the salt, so the server logs none of it: not if it fails (in the
    // transaction), and not for how long it ran (which is written once the transaction is over,
    // so for the session, which ends with the statement). Nothing in the statement can stop a
    // server set to log every statement as it arrives (it's logged before it runs): its caller
    // sends pg-control's `QUIET` first, as a batch of its own on the same session (rolld's
    // `Su::run_quiet`).
    let mut update = String::from(
        "BEGIN;\nSET LOCAL search_path = pg_catalog, pg_temp;\n",
    );
    update.push_str(SUPERUSER);
    update.push_str("SET LOCAL standard_conforming_strings = on;\nSET LOCAL log_min_error_statement = 'panic';\nSET log_min_duration_statement = -1;\n");
    update.push_str(NO_EVENT_TRIGGERS_LOCAL);
    update.push_str(DDL_BEGINS);
    // The functions first, always: the salt then comes well past the start of a running
    // statement that Postgres shows the roles that may read other sessions' (`pg_stat_activity`:
    // `track_activity_query_size`, 1024 bytes unless the server was given more).
    update.push_str(&functions_sql());
    // What the rewrite writes: each masked column, the same column of every partition and
    // inheritance child (`pg_inherits`), and every column a foreign key's `ON UPDATE CASCADE`,
    // `SET NULL` or `SET DEFAULT` rewrites when one of those changes (another table's, which
    // Postgres's own trigger updates as the rows are: its triggers and rules would fire, its
    // constraints and defaults run), and so on down. `roll_tree` is their tables.
    let (owners, columns): (Vec<String>, Vec<String>) =
        tables.iter().flat_map(|((schema, table), rewrites)| rewrites.keys().map(move |c| (literal(&format!("{}.{}", ident(schema), ident(table))), literal(c)))).unzip();
    update.push_str(&format!(
        "CREATE TEMP TABLE roll_reach ON COMMIT DROP AS WITH RECURSIVE t(rel, col) AS (SELECT m.rel::oid, m.col::name COLLATE pg_catalog.\"C\" FROM unnest(ARRAY[{}]::regclass[], ARRAY[{}]::text[]) AS m(rel, col) \
         UNION SELECT n.rel, n.col FROM t CROSS JOIN LATERAL (\
         SELECT i.inhrelid AS rel, t.col FROM pg_catalog.pg_inherits i WHERE i.inhparent = t.rel \
         UNION ALL SELECT k.conrelid, fa.attname FROM pg_catalog.pg_attribute pa JOIN pg_catalog.pg_constraint k ON k.contype = 'f' AND k.confrelid = pa.attrelid AND pa.attnum = ANY (k.confkey) AND k.confupdtype IN ('c', 'n', 'd') \
         CROSS JOIN LATERAL unnest(k.conkey, k.confkey) AS u(fk, pk) JOIN pg_catalog.pg_attribute fa ON fa.attrelid = k.conrelid AND fa.attnum = u.fk \
         WHERE pa.attrelid = t.rel AND pa.attname = t.col AND (k.confupdtype <> 'c' OR u.pk = pa.attnum)) AS n) SELECT rel, col FROM t;\n\
         CREATE TEMP TABLE roll_tree ON COMMIT DROP AS SELECT DISTINCT rel FROM roll_reach;\n",
        owners.join(", "),
        columns.join(", ")
    ));
    update.push_str("SELECT pg_temp.roll_refuse_owner_code();\n");
    update.push_str(
        "CREATE TEMP TABLE roll_triggers ON COMMIT DROP AS SELECT tgrelid::regclass::text AS rel, tgname, tgenabled FROM pg_catalog.pg_trigger WHERE NOT tgisinternal AND tgrelid IN (SELECT rel FROM roll_tree);\n\
         CREATE TEMP TABLE roll_rules ON COMMIT DROP AS SELECT ev_class::regclass::text AS rel, rulename, ev_enabled FROM pg_catalog.pg_rewrite WHERE ev_class IN (SELECT rel FROM roll_tree) AND rulename <> '_RETURN' AND ev_enabled <> 'D';\n",
    );
    update.push_str("DO $roll$ DECLARE r record; BEGIN FOR r IN SELECT DISTINCT rel FROM roll_triggers LOOP EXECUTE pg_catalog.format('ALTER TABLE ONLY %s DISABLE TRIGGER USER', r.rel); END LOOP; \
                     FOR r IN SELECT * FROM roll_rules LOOP EXECUTE pg_catalog.format('ALTER TABLE %s DISABLE RULE %I', r.rel, r.rulename); END LOOP; END $roll$;\n");
    // The foreign keys a rule is carried along are checked once every row is rewritten, not as
    // each table is: a key's new values and the rows that reference them are written by separate
    // statements, so in between one side holds values the other doesn't yet. Each is made
    // `DEFERRABLE INITIALLY DEFERRED` for this transaction (its triggers only: no other row of the
    // catalog, no name, no index changes, and nothing is dropped and made again), checked in full
    // by Postgres's own triggers before anything is put back (`SET CONSTRAINTS ALL IMMEDIATE`: a
    // pair that doesn't match fails the masking), then put back exactly as it was. Rows are still
    // rewritten in `origin`: every foreign key holds. A key `ON UPDATE RESTRICT` is checked at once
    // whatever its constraint says, which [`write_order`] and [`Rewrite::aside`] answer.
    let defer: Vec<&&ForeignKey> = along.iter().filter(|fk| fk.enforced).collect();
    if !defer.is_empty() {
        let (rels, names): (Vec<String>, Vec<String>) = defer.iter().map(|fk| (literal(&format!("{}.{}", ident(&fk.table.0), ident(&fk.table.1))), literal(&fk.name))).unzip();
        update.push_str(&format!(
            "CREATE TEMP TABLE roll_defer ON COMMIT DROP AS SELECT k.conrelid::regclass::text AS rel, k.conname, k.condeferrable, k.condeferred FROM pg_catalog.pg_constraint k \
             JOIN unnest(ARRAY[{}]::regclass[], ARRAY[{}]::text[]) AS d(rel, name) ON k.conrelid = d.rel AND k.conname = d.name WHERE k.contype = 'f' AND k.conparentid = 0;\n\
             DO $roll$ DECLARE r record; BEGIN FOR r IN SELECT * FROM roll_defer LOOP EXECUTE pg_catalog.format('ALTER TABLE %s ALTER CONSTRAINT %I DEFERRABLE INITIALLY DEFERRED', r.rel, r.conname); END LOOP; END $roll$;\n",
            rels.join(", "),
            names.join(", ")
        ));
    }
    // For this transaction only (dropped at its end; temporary, so never in the write-ahead log),
    // readable by the superuser alone, and made while no event trigger fires (it's DDL).
    update.push_str(&format!("CREATE TEMP TABLE roll_salt ON COMMIT DROP AS SELECT {}::text AS salt;\n", literal(salt.expose())));
    update.push_str(DDL_ENDS);
    let mut after = Vec::new();
    // Every table's rewrite, then what each set aside taken back, in [`write_order`]: a column
    // that references a key `ON UPDATE RESTRICT` is set aside before the key is rewritten, and
    // taken back before the key's own values are, so the key never sees a row that still holds
    // one of its old values (set-aside values start where no value does).
    let order = write_order(sets.keys().copied(), &along);
    for at in &order {
        let ((schema, table), sets) = (at, &sets[at]);
        let t = format!("{}.{}", ident(schema), ident(table));
        let rewrite = format!("UPDATE {t} SET {}", sets.rewrite.join(", "));
        // Run where its rows are counted against the table's, and where a unique index that isn't
        // followed to the paths inside JSON it rewrote, and refuses the one pass it gets, is named
        // with why (`roll_rewrite`). The statement goes in as one literal.
        let columns: Vec<String> = sets.json.iter().map(|c| literal(c)).collect();
        update.push_str(&format!("SELECT pg_temp.roll_rewrite({}, {}::regclass, ARRAY[{}]::text[]);\n", literal(&rewrite), literal(&t), columns.join(", ")));
        // Maintenance runs as the table's owner, with a safe search_path (PostgreSQL 17+).
        after.push(format!("VACUUM (FULL, ANALYZE) {t}"));
    }
    for at in &order {
        let ((schema, table), sets) = (at, &sets[at]);
        let t = format!("{}.{}", ident(schema), ident(table));
        // The values set aside, taken back: only where a unique index covers one of the columns
        // or reads one of the paths (a second pass over the table, so not where none does).
        if !sets.back.is_empty() {
            let back: Vec<&str> = sets.back.iter().map(|(_, set)| set.as_str()).collect();
            let any: Vec<&str> = sets.back.iter().map(|(when, _)| when.as_str()).collect();
            update.push_str(&format!("UPDATE {t} SET {} WHERE {};\n", back.join(", "), any.join(" OR ")));
        }
    }
    if !defer.is_empty() {
        update.push_str("SET CONSTRAINTS ALL IMMEDIATE;\n");
    }
    update.push_str(DDL_BEGINS);
    if !defer.is_empty() {
        update.push_str(
            "DO $roll$ DECLARE r record; BEGIN FOR r IN SELECT * FROM roll_defer LOOP EXECUTE pg_catalog.format('ALTER TABLE %s ALTER CONSTRAINT %I %s', r.rel, r.conname, \
             CASE WHEN NOT r.condeferrable THEN 'NOT DEFERRABLE' WHEN r.condeferred THEN 'DEFERRABLE INITIALLY DEFERRED' ELSE 'DEFERRABLE INITIALLY IMMEDIATE' END); END LOOP; END $roll$;\n",
        );
    }
    update.push_str(
        "DO $roll$ DECLARE r record; BEGIN FOR r IN SELECT * FROM roll_triggers LOOP EXECUTE pg_catalog.format('ALTER TABLE ONLY %s %s TRIGGER %I', r.rel, \
         CASE r.tgenabled WHEN 'A' THEN 'ENABLE ALWAYS' WHEN 'R' THEN 'ENABLE REPLICA' WHEN 'D' THEN 'DISABLE' ELSE 'ENABLE' END, r.tgname); END LOOP; \
         FOR r IN SELECT * FROM roll_rules LOOP EXECUTE pg_catalog.format('ALTER TABLE %s %s RULE %I', r.rel, \
         CASE r.ev_enabled WHEN 'A' THEN 'ENABLE ALWAYS' WHEN 'R' THEN 'ENABLE REPLICA' ELSE 'ENABLE' END, r.rulename); END LOOP; END $roll$;\n",
    );
    update.push_str("COMMIT;");
    // A materialized view refreshes as its owner (the branch's role), never as the superuser.
    after.push(
        "SET search_path = pg_catalog, pg_temp; SET ROLE NONE; SET session_replication_role = replica; \
         DO $roll$ BEGIN IF pg_catalog.current_setting('server_version_num')::int >= 170000 THEN PERFORM pg_catalog.set_config('event_triggers', 'off', false); END IF; END $roll$; \
         DO $roll$ DECLARE v record; BEGIN FOR v IN SELECT schemaname, matviewname FROM pg_catalog.pg_matviews WHERE ispopulated LOOP \
         EXECUTE pg_catalog.format('REFRESH MATERIALIZED VIEW %I.%I', v.schemaname, v.matviewname); END LOOP; END $roll$"
            .into(),
    );
    after.push("CHECKPOINT".into());
    Ok(Plan { update, after })
}

/// The functions the realistic rules and the JSON paths call (`mask.sql`), with the word lists
/// in place: made in the masking session's own `pg_temp`, whatever the rules (see [`postgres`]).
fn functions_sql() -> String {
    let mut sql = String::from(include_str!("mask.sql"));
    for (name, list) in [(":first:", FIRST), (":last:", LAST), (":city:", CITY), (":street:", STREET), (":way:", WAY)] {
        sql = sql.replace(name, &literal(list));
    }
    sql
}

/// A Postgres column's rule that leaves it as it is, where it would be masked by default (it looks
/// like people's data, and its parent has rules): the project's word that it isn't.
pub const KEEP: &str = "keep";

/// Whether `rule` is one a Postgres column can have.
pub fn is_rule(rule: &str) -> bool {
    let rule = rule.trim();
    matches!(rule, "null" | "redact" | "hash" | "email") || REALISTIC.contains(&rule) || rule.starts_with("fixed:")
}

/// A quoted identifier: any name, as itself.
fn ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// A quoted string literal (standard strings: only `'` needs doubling).
fn literal(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// The NoSQL masks (`keyspace.table.column`) that name a column of a primary key, in the
/// parent's schema (roll nosql's `/schema`): the table, or a view of it keyed by that column,
/// can't be read with it masked (a key reaches its reader however the rows are masked), so the
/// preview's pages would fail. One line per problem; columns the schema doesn't have yet (a
/// migration may add them) are none.
pub fn nosql_key_masks(schema: &serde_json::Value, columns: &BTreeMap<String, String>) -> Vec<String> {
    let has = |t: &serde_json::Value, column: &str| {
        ["partition_key", "clustering_key"].iter().any(|k| t[k].as_array().is_some_and(|a| a.iter().any(|c| c == column)))
    };
    let mut out = Vec::new();
    for path in columns.keys() {
        let mut parts = path.splitn(3, '.');
        let (Some(ks), Some(table), Some(column)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let Some(k) = schema["keyspaces"].as_array().into_iter().flatten().find(|k| k["name"] == ks) else { continue };
        let tables = k["tables"].as_array().into_iter().flatten();
        if tables.filter(|t| t["name"] == table).any(|t| has(t, column)) {
            out.push(format!("{path} is in {ks}.{table}'s primary key, and a table can't be read with a key column masked: mask its other columns"));
            continue;
        }
        for v in k["views"].as_array().into_iter().flatten().filter(|v| v["base_table"] == table && has(v, column)) {
            out.push(format!("{path} is in the key of the view {ks}.{}, which can't be read with it masked: mask other columns, or drop the view from what the preview reads", v["name"].as_str().unwrap_or_default()));
        }
    }
    out
}

/// A search mask's index and field (`index.field`): an index name can hold dots (`logs.2024`), so
/// the split is after the longest prefix that's one of `indices` (the cluster's), else at the
/// first dot.
pub fn split_mask<'a>(spec: &'a str, indices: &[String]) -> Option<(&'a str, &'a str)> {
    let longest = spec.match_indices('.').map(|(i, _)| i).filter(|&i| indices.iter().any(|x| x == &spec[..i])).max();
    match longest {
        Some(i) => Some((&spec[..i], &spec[i + 1..])),
        None => spec.split_once('.'),
    }
}

/// The search types a string goes into (`constant_keyword` takes only its one value, so not it).
const SEARCH_TEXT: [&str; 8] = ["text", "keyword", "match_only_text", "wildcard", "search_as_you_type", "semantic_text", "completion", "token_count"];

/// Search field masks that can't work against a `_mapping` answer (index → `mappings`): `redact`
/// and `email` write a string, which only a text-like field takes (a `dense_vector`, a number, a
/// date would refuse it and fail the masking, and the preview with it); such a field can only be
/// `remove`d. One line per problem; a field the mapping doesn't have yet (a document may add it)
/// is none.
/// `indices`: the cluster's, so an index whose name has dots is split off whole ([`split_mask`]).
pub fn search_field_masks(mapping: &serde_json::Value, fields: &BTreeMap<String, String>, indices: &[String]) -> Vec<String> {
    const TEXT: [&str; 8] = SEARCH_TEXT;
    let mut out = Vec::new();
    for (spec, rule) in fields {
        if rule == "remove" {
            continue;
        }
        let Some((index, path)) = split_mask(spec, indices) else { continue };
        // The index as named, or every index an alias or pattern answered for (`GET /<it>/_mapping`
        // is keyed by the real names): the first that says the field isn't text.
        let named: Vec<&serde_json::Value> = match mapping.get(index) {
            Some(m) => vec![m],
            None => mapping.as_object().into_iter().flatten().map(|(_, m)| m).collect(),
        };
        let Some(props) = named.iter().map(|m| &m["mappings"]["properties"]).find(|props| field_type(props, path).is_some_and(|t| !TEXT.contains(&t.as_str()) && t != "?")).or_else(|| named.first().map(|m| &m["mappings"]["properties"])) else { continue };
        if let Some(t) = field_type(props, path).filter(|t| !TEXT.contains(&t.as_str()) && t != "?") {
            let a = if t.starts_with(['a', 'e', 'i', 'o', 'u']) { "an" } else { "a" };
            out.push(format!("{spec} is {a} {t} field: {rule} writes a string it won't take; use remove"));
        }
    }
    out
}

/// A field's mapping type down `path` through objects' `properties` (nested ones too), if the
/// mapping has it.
fn field_type(props: &serde_json::Value, path: &str) -> Option<String> {
    let mut at = props;
    let parts: Vec<&str> = path.split('.').collect();
    for (i, part) in parts.iter().enumerate() {
        let f = at.get(*part)?;
        if i == parts.len() - 1 {
            return Some(f["type"].as_str().unwrap_or(if f.get("properties").is_some() { "object" } else { "?" }).to_string());
        }
        at = &f["properties"];
    }
    None
}

// ── Mask suggestions: columns that look like they hold people's data ──

/// The most columns (or fields) read from one parent for suggestions: past it, the rest aren't
/// looked at (a schema that large is named in `unread`, not read whole).
pub const SUGGEST_COLUMNS_MAX: usize = 2000;

/// A column of a parent (or a search field), as [`suggest`] reads it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Column {
    /// As a mask names it: `schema.table.column`, `keyspace.table.column` or `index.field`.
    pub path: String,
    /// The product's type (`character varying(255)`, `text`, `keyword`), when it says.
    pub r#type: Option<String>,
    /// A null would fail the masking: Postgres's `NOT NULL`, or a unique index `NULLS NOT
    /// DISTINCT` covers it.
    pub not_null: bool,
    /// A unique index covers it: one value for every row (`redact`) would fail the masking.
    pub unique: bool,
    /// What a mask may write into it, whatever its name says (Postgres's constraints and types).
    pub takes: Takes,
    /// Postgres: the columns (`schema.table.column`) of the foreign keys that point at it, which a
    /// rule on it is carried to ([`ForeignKey`]; a cascade's are rewritten with it).
    pub carries: Vec<String>,
    /// A name on its path (a schema's, a table's or the column's own) has a dot, so no mask can
    /// name it (`schema.table.column` would split it elsewhere): `path` has each such dot as `_`,
    /// for [`suggest`] to read what it holds and for saying which, never to be sent as a mask.
    /// One that looks like people's data fails what's masked by default closed.
    pub dotted: bool,
}

/// What a mask may write into a column without failing the masking (and the preview with it).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Takes {
    /// A value of its type, as [`suggest`] picks it.
    #[default]
    Any,
    /// Only a null: an array, a range, an enum or a composite (no text or typed value of
    /// [`RULES`] fits one), or a column of a foreign key (another value would point nowhere).
    Null,
    /// Nothing: another value or a null could break what holds it (a CHECK, a domain's
    /// constraints, a unique index's expression or predicate, an exclusion constraint, a
    /// partition key; a key whose rule couldn't be carried to a column that references it).
    Nothing,
}

/// What kind of people's data a column's name says it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Personal {
    Email,
    Name,
    Phone,
    Address,
    BirthDate,
    Ip,
    /// A national id, tax id or passport number: unique per person and joined on, so hashed.
    NationalId,
    /// A bank account or a card's number.
    Financial,
    /// A secret, token or key: nothing a preview needs, so emptied.
    Secret,
}

impl Personal {
    pub fn why(self) -> &'static str {
        match self {
            Personal::Email => "an email address",
            Personal::Name => "a person's name",
            Personal::Phone => "a phone number",
            Personal::Address => "a postal address",
            Personal::BirthDate => "a date of birth",
            Personal::Ip => "an IP address",
            Personal::NationalId => "a national id, tax id or passport number",
            Personal::Financial => "a bank account or card number",
            Personal::Secret => "a secret, token or key",
        }
    }
}

/// A rule suggested for a column, and why.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub rule: String,
    pub why: &'static str,
    /// The columns the rule is carried to: a key's foreign keys' ([`Column::carries`]).
    pub carries: Vec<String>,
}

/// A name's words, lowercase: `snake_case`, `camelCase`, `kebab-case`, dots and acronyms
/// (`IPAddress` is `ip address`) split.
pub fn words(name: &str) -> Vec<String> {
    let chars: Vec<char> = name.chars().collect();
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if !c.is_alphanumeric() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        let prev = i.checked_sub(1).map(|j| chars[j]);
        let next = chars.get(i + 1).copied();
        // A new word at `aB`, `a1`/`1a`, and at the last capital of a run before a lowercase (`IPAddress`).
        let boundary = c.is_uppercase() && prev.is_some_and(|p| p.is_lowercase() || p.is_ascii_digit())
            || c.is_uppercase() && prev.is_some_and(char::is_uppercase) && next.is_some_and(char::is_lowercase)
            || c.is_ascii_digit() != prev.is_some_and(|p| p.is_ascii_digit()) && prev.is_some_and(char::is_alphanumeric);
        if boundary && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        cur.extend(c.to_lowercase());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Words that say what they are even glued to others in one lowercase word (Postgres folds an
/// unquoted `EmailAddress` to `emailaddress`; `homephone`, `useremail`), longest first.
const GLUED: [&str; 12] = ["firstname", "birthdate", "lastname", "fullname", "birthday", "passport", "address", "surname", "secret", "email", "phone", "token"];

/// Words that hold one of [`GLUED`] and are something else.
const GLUED_NOT: [&str; 17] = [
    "microphone", "headphone", "earphone", "megaphone", "saxophone", "xylophone", "gramophone", "smartphone", "iphone", "phonem", "phonet", "phonic", "phonolog", "secretar", "secretion",
    "tokeniz", "addressable",
];

/// `words` with a word glued from several split around the [`GLUED`] word in it, and a word of
/// [`NOT_THE_VALUE`] after it split off too (`emailverifiedat` is `email verified at`).
fn unglue(words: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for w in words {
        let found = GLUED.iter().find_map(|g| w.find(g).map(|i| (i, *g))).filter(|(_, g)| w.len() > g.len() && !GLUED_NOT.iter().any(|n| w.contains(n)));
        let Some((i, g)) = found else {
            out.push(w);
            continue;
        };
        let (head, tail) = (&w[..i], &w[i + g.len()..]);
        if !head.is_empty() {
            out.push(head.to_string());
        }
        out.push(g.to_string());
        match NOT_THE_VALUE.iter().find(|n| n.len() >= 4 && tail.len() > n.len() && tail.starts_with(*n)) {
            Some(n) => out.extend([n.to_string(), tail[n.len()..].to_string()]),
            None if !tail.is_empty() => out.push(tail.to_string()),
            None => {}
        }
    }
    out
}

/// Whether `words` holds `phrase` as consecutive words, or (a phrase of several words) glued as
/// one (`firstname`, `phonenumber`).
fn has(words: &[String], phrase: &[&str]) -> bool {
    words.windows(phrase.len()).any(|w| w.iter().zip(phrase).all(|(a, b)| a == b)) || (phrase.len() > 1 && words.iter().any(|w| *w == phrase.concat()))
}

/// The last word, when it says the column is about the value, not the value: when it was set
/// (`email_verified_at`), a reference to another row (`address_id`), a count, a flag or a kind.
const NOT_THE_VALUE: [&str; 24] = [
    "at", "on", "id", "ids", "uuid", "count", "verified", "confirmed", "enabled", "disabled", "sent", "status", "type", "kind", "template", "format", "length", "domain", "provider",
    "expires", "expiry", "version", "policy", "required",
];

/// A flag's first word (`is_email_verified`, `has_phone`).
const FLAG: [&str; 6] = ["is", "has", "can", "should", "allow", "needs"];

/// Words before `address` that make it a machine's, not a postal one (`mac_address`).
const NOT_POSTAL: [&str; 27] = [
    "mac", "wallet", "contract", "host", "server", "node", "peer", "bind", "listen", "proxy", "gateway", "hardware", "memory", "base", "return", "web", "url", "bitcoin", "btc", "eth",
    "ethereum", "crypto", "deposit", "multicast", "broadcast", "token", "validator",
];

/// Words before `id number` that make it a person's (`order_id_number` isn't).
const ID_OF_PERSON: [&str; 13] = ["national", "personal", "citizen", "government", "voter", "resident", "identity", "person", "user", "customer", "member", "employee", "patient"];

/// Tables (or a field's parent object) that are about people: a bare `name` there is a person's.
const PEOPLE: [&str; 30] = [
    "user", "customer", "person", "people", "member", "contact", "employee", "staff", "account", "profile", "author", "patient", "student", "client", "subscriber", "applicant",
    "candidate", "guest", "owner", "recipient", "sender", "buyer", "driver", "passenger", "lead", "visitor", "teacher", "attendee", "tenant", "billing",
];

/// What people's data a column named `name` holds, in `within` (its table, or a search field's
/// index and parent objects: the last part is what's looked at). Names only, case-insensitive.
///
/// Left out on purpose: a username, login or handle, and a password or its hash (they're how a
/// preview's test accounts sign in: masking them locks those out), `filename`/`hostname`/`*_name`
/// of things, `*_at` times, `*_id` references (but a national or tax id), counts, flags and
/// kinds. A bare `name` counts only on a table about people (`users.name`, not `products.name`).
pub fn personal(within: &str, name: &str) -> Option<Personal> {
    let w = unglue(words(name));
    let (first, last) = (w.first()?.as_str(), w.last()?.as_str());
    let any = |phrases: &[&[&str]]| phrases.iter().any(|p| has(&w, p));
    // A person's id number, not another row's (`order_id_number`).
    let id_number = w.iter().enumerate().any(|(i, x)| {
        let at = |j: usize, s: &str| w.get(j).is_some_and(|y| y == s);
        (x == "idnumber" || x == "id" && at(i + 1, "number")) && (i == 0 || ID_OF_PERSON.contains(&w[i - 1].as_str()))
    });
    // Ids that are the person's own, before `*_id` is left out.
    if (id_number || any(&[&["ssn"], &["social", "security"], &["national", "id"], &["national", "insurance"], &["tax", "id"], &["tax", "number"], &["passport"], &["driver", "license"], &["drivers", "license"], &["driving", "licence"], &["personal", "id"]]))
        && !FLAG.contains(&first)
        && (last == "id" || !NOT_THE_VALUE.contains(&last))
    {
        return Some(Personal::NationalId);
    }
    // When someone was born, before `*_at`/`*_on` times are left out.
    if w.len() >= 2 && matches!(last, "at" | "on") && matches!(w[w.len() - 2].as_str(), "born" | "birth") && !FLAG.contains(&first) {
        return Some(Personal::BirthDate);
    }
    if FLAG.contains(&first) || NOT_THE_VALUE.contains(&last) {
        return None;
    }
    let secret = any(&[&["secret"], &["token"], &["api", "key"], &["private", "key"], &["secret", "key"], &["access", "key"], &["otp"], &["totp"], &["mfa", "seed"], &["recovery", "code"], &["recovery", "codes"]]);
    // A password (or its hash, salt or digest) is how test accounts sign in: never suggested.
    if !secret && any(&[&["password"], &["passwd"]]) {
        return None;
    }
    if secret {
        return Some(Personal::Secret);
    }
    // `mail` alone, or a mail address; not a mail server or host.
    if any(&[&["email"], &["mail", "address"]]) || last == "mail" {
        return Some(Personal::Email);
    }
    if any(&[&["ip"], &["ipv", "4"], &["ipv", "6"], &["ip", "address"], &["remote", "addr"]]) {
        return Some(Personal::Ip);
    }
    if any(&[&["iban"], &["card", "number"], &["credit", "card"], &["account", "number"], &["bank", "account"], &["routing", "number"], &["sort", "code"], &["cvv"], &["cvc"]]) {
        return Some(Personal::Financial);
    }
    if any(&[&["phone"], &["telephone"], &["tel"], &["fax"], &["msisdn"], &["cellphone"], &["mobile", "number"], &["mobile", "no"]]) || w == ["mobile"] {
        return Some(Personal::Phone);
    }
    if any(&[&["birth", "date"], &["date", "of", "birth"], &["birthdate"], &["birthday"], &["dob"], &["born"]]) {
        return Some(Personal::BirthDate);
    }
    let postal = w.iter().enumerate().any(|(i, x)| (x == "address" || x == "addr") && (i == 0 || !NOT_POSTAL.contains(&w[i - 1].as_str())));
    if postal || any(&[&["street"], &["city"], &["postcode"], &["postal", "code"], &["zip"], &["zip", "code"], &["house", "number"]]) {
        return Some(Personal::Address);
    }
    let person = ["first", "last", "full", "given", "family", "middle", "maiden", "legal", "display", "contact", "customer", "recipient", "holder", "cardholder", "patient", "employee", "guardian", "sender", "billing", "shipping"];
    if w.len() >= 2 && last == "name" && person.contains(&w[w.len() - 2].as_str()) || any(&[&["surname"], &["forename"], &["firstname"], &["lastname"], &["fullname"]]) {
        return Some(Personal::Name);
    }
    if w.len() == 1 && first == "name" {
        let table = within.rsplit('.').next().unwrap_or(within);
        let about_people = words(table).iter().any(|t| {
            let one = t.strip_suffix('s').unwrap_or(t);
            PEOPLE.contains(&t.as_str()) || PEOPLE.contains(&one)
        });
        return about_people.then_some(Personal::Name);
    }
    None
}

/// A Postgres type as `format_type` writes it (`character varying(11)`, `timestamp(3) with time
/// zone`, `public.citext`, `bigint[]`): its name without the modifier or schema, the length in
/// the modifier, and whether it's an array.
fn pg_type(ty: &str) -> (String, Option<usize>, bool) {
    let ty = ty.trim().to_ascii_lowercase();
    let array = ty.ends_with("[]");
    let ty = ty.trim_end_matches("[]");
    let (name, len) = match (ty.find('('), ty.find(')')) {
        (Some(a), Some(b)) if a < b => {
            let len = ty[a + 1..b].split(',').next().and_then(|n| n.trim().parse().ok());
            (format!("{} {}", ty[..a].trim(), ty[b + 1..].trim()).trim().to_string(), len)
        }
        _ => (ty.to_string(), None),
    };
    let name = if name.starts_with('"') { name } else { name.rsplit('.').next().unwrap_or(&name).to_string() };
    (name, len, array)
}

/// Postgres's own types a string is written into.
const PG_TEXT: [&str; 7] = ["text", "citext", "character varying", "varchar", "character", "char", "bpchar"];

/// Postgres's built-in ranges and multiranges: no rule but `null` fits one.
const PG_RANGES: [&str; 12] = [
    "int4range", "int8range", "numrange", "tsrange", "tstzrange", "daterange", "int4multirange", "int8multirange", "nummultirange", "tsmultirange", "tstzmultirange", "datemultirange",
];

/// The most characters a text rule writes (`email`: `user-` + 12 + `@example.invalid`; `hash`:
/// an md5; a word-list rule: its longest picks, a street's number up to 998). `phone`, `postcode`
/// and `format` write the value's own length, so they fit wherever the value did.
fn width(rule: &str) -> usize {
    let longest = |list: &str| list.split(' ').map(str::len).max().unwrap_or(0);
    let street = 3 + 1 + longest(STREET) + 1 + longest(WAY);
    match rule {
        "email" => 33,
        "hash" => 32,
        "redact" => 3,
        "first_name" => longest(FIRST),
        "last_name" => longest(LAST),
        "name" => longest(FIRST) + 1 + longest(LAST),
        "city" => longest(CITY),
        "street" => street,
        "address" => street + 2 + longest(CITY),
        _ => 0,
    }
}

/// The realistic rule for a column named `name` that holds `what`, for a reviewer to read a
/// list by: which part of a name or an address its words say it is. `None`: the kinds that
/// stay `redact` (a date of birth, an IP address or a secret has no shape worth keeping).
fn realistic(what: Personal, name: &str) -> Option<&'static str> {
    let w = unglue(words(name));
    let any = |of: &[&str]| w.iter().any(|x| of.contains(&x.as_str()));
    Some(match what {
        Personal::Name if any(&["first", "given", "middle", "forename", "firstname"]) => "first_name",
        Personal::Name if any(&["last", "family", "surname", "maiden", "lastname"]) => "last_name",
        Personal::Name => "name",
        Personal::Phone => "phone",
        Personal::Address if any(&["city"]) => "city",
        Personal::Address if any(&["street"]) => "street",
        Personal::Address if any(&["zip", "postcode", "postal"]) => "postcode",
        // A house number: its own shape.
        Personal::Address if any(&["house"]) => "format",
        Personal::Address => "address",
        Personal::NationalId | Personal::Financial => "format",
        _ => return None,
    })
}

/// Whether a column of `kind` with type `ty` holds text (`None`: the product didn't say).
fn is_text(kind: crate::Kind, ty: Option<&str>) -> bool {
    let Some(ty) = ty else { return true };
    match kind {
        crate::Kind::Postgres => {
            let (name, _, array) = pg_type(ty);
            !array && PG_TEXT.contains(&name.as_str())
        }
        crate::Kind::Search => SEARCH_TEXT.contains(&ty),
        crate::Kind::Nosql => ["text", "varchar", "ascii"].contains(&ty.to_ascii_lowercase().as_str()),
        _ => false,
    }
}

/// The rule a Postgres column holding `what` takes: what its type and constraints can hold
/// (a word-list rule, `redact` and `hash` write text that must fit its length, `null` needs a
/// nullable column), one value per row where a unique index covers it, nothing where only a null
/// fits and it can't hold one. A column no unique index covers gets the rule that reads like
/// its data ([`realistic`]), then `format`, which always fits; one a unique index covers stays
/// with `email` and `hash`, whose outputs differ under any collation.
fn postgres_rule(what: Personal, c: &Column) -> Option<String> {
    let null = || (!c.not_null).then(|| "null".to_string());
    let (name, len, array) = pg_type(c.r#type.as_deref().unwrap_or("text"));
    match c.takes {
        Takes::Nothing => return None,
        Takes::Null => return null(),
        Takes::Any if array || PG_RANGES.contains(&name.as_str()) => return null(),
        Takes::Any => {}
    }
    if PG_TEXT.contains(&name.as_str()) {
        let named = c.path.rsplit('.').next().unwrap_or_default();
        let tried: &[&str] = match (what, realistic(what, named)) {
            (Personal::Secret, _) if !c.not_null => &["null"],
            (Personal::Email, _) if c.unique => &["email", "hash"],
            (Personal::Email, _) => &["email", "redact"],
            _ if c.unique => &["hash"],
            (_, Some(rule)) => &[rule, "format"],
            _ => &["redact"],
        };
        // The first that fits the column's length; else a null where it can hold one.
        return tried.iter().find(|r| len.is_none_or(|n| width(r) <= n)).map(|r| r.to_string()).or_else(null);
    }
    if !c.not_null {
        return null();
    }
    // A column that must keep a value of its type: one that type takes, where one per row will do.
    if c.unique {
        return None;
    }
    let fixed = match name.as_str() {
        "date" | "timestamp without time zone" | "timestamp with time zone" | "timestamp" | "timestamptz" => "1970-01-01",
        "inet" | "cidr" => "0.0.0.0",
        "smallint" | "integer" | "bigint" | "numeric" | "decimal" | "real" | "double precision" => "0",
        _ => return None,
    };
    Some(format!("fixed:{fixed}"))
}

/// The rule a search field holding `what` takes: `redact` and `email` write a string, so only into
/// a text-like field ([`search_field_masks`]); the others are removed.
fn search_rule(what: Personal, c: &Column) -> String {
    let text = c.r#type.as_deref().is_none_or(|t| SEARCH_TEXT.contains(&t));
    match what {
        Personal::Secret => "remove",
        Personal::Email if text => "email",
        _ if text => "redact",
        _ => "remove",
    }
    .into()
}

/// Whether a NoSQL rule is Cassandra's `mask_hash`, which roll nosql refuses as a mask: its digest
/// tells a value to whoever hashes a guess. One saved before that is read as `mask_default()`
/// ([`crate::Settings::parse`]).
pub fn nosql_hash(rule: &str) -> bool {
    let name = rule.split('(').next().unwrap_or_default().trim().to_ascii_lowercase();
    name.strip_prefix("system.").unwrap_or(&name).trim_matches('"') == "mask_hash"
}

/// The rule a NoSQL column holding `what` takes: a Cassandra mask function, which any column's
/// type takes.
fn nosql_rule(what: Personal) -> String {
    match what {
        Personal::Secret => "mask_null()",
        _ => "mask_default()",
    }
    .into()
}

/// Whether column `c` of a `kind` parent looks like it holds people's data, and the rule for it
/// (`None`: it doesn't, or no rule fits its type). Booleans never do, and a `*_id` is a national
/// or tax id only when it holds text (a number is a reference to another row).
pub fn suggest(kind: crate::Kind, c: &Column) -> Option<Suggestion> {
    if c.r#type.as_deref().is_some_and(|t| t.eq_ignore_ascii_case("boolean") || t.eq_ignore_ascii_case("bool")) {
        return None;
    }
    let (within, name) = c.path.rsplit_once('.')?;
    let what = personal(within, name)?;
    if what == Personal::NationalId && unglue(words(name)).last().is_some_and(|l| l == "id") && !is_text(kind, c.r#type.as_deref()) {
        return None;
    }
    let rule = match kind {
        crate::Kind::Postgres => postgres_rule(what, c)?,
        crate::Kind::Search => search_rule(what, c),
        crate::Kind::Nosql => nosql_rule(what),
        _ => return None,
    };
    Some(Suggestion { rule, why: what.why(), carries: c.carries.clone() })
}

/// A NoSQL schema's columns (roll nosql's `/schema`) that can be masked: not the system
/// keyspaces', and not a column of a table's key or of the key of a view of it
/// ([`nosql_key_masks`]); one whose name has a dot is [`Column::dotted`]. At most `max`.
pub fn nosql_columns(schema: &serde_json::Value, max: usize) -> Vec<Column> {
    let mut out = Vec::new();
    for k in schema["keyspaces"].as_array().into_iter().flatten() {
        let ks = k["name"].as_str().unwrap_or_default();
        if ks.is_empty() || ks.starts_with("system") {
            continue;
        }
        for t in k["tables"].as_array().into_iter().flatten() {
            let table = t["name"].as_str().unwrap_or_default();
            for c in t["columns"].as_array().into_iter().flatten() {
                let Some(name) = c["name"].as_str() else { continue };
                if out.len() >= max {
                    return out;
                }
                let path = format!("{ks}.{table}.{name}");
                if !nosql_key_masks(schema, &[(path.clone(), String::new())].into_iter().collect()).is_empty() {
                    continue;
                }
                // A quoted CQL name may hold a dot, which no mask can name ([`Column::dotted`]).
                let dotted = name.contains('.');
                let path = if dotted { format!("{ks}.{table}.{}", name.replace('.', "_")) } else { path };
                out.push(Column { path, r#type: c["type"].as_str().map(str::to_string), dotted, ..Column::default() });
            }
        }
    }
    out
}

/// Whether a search index's fields are offered for masks: not a system index (`.…`), but a data
/// stream's backing index (`.ds-…`) is the stream's documents.
pub fn search_index_offered(index: &str) -> bool {
    !index.starts_with('.') || index.starts_with(".ds-")
}

/// A `_mapping` answer's fields (`index.a.b`), leaves only (an object's fields are walked; a
/// multi-field such as `name.raw` is the same value, masked with it), of the indices
/// [`search_index_offered`] offers. At most `max`.
pub fn search_columns(mapping: &serde_json::Value, max: usize) -> Vec<Column> {
    fn walk(props: &serde_json::Value, prefix: &str, depth: usize, max: usize, out: &mut Vec<Column>) {
        for (name, f) in props.as_object().into_iter().flatten() {
            if out.len() >= max || depth > 20 {
                return;
            }
            let path = format!("{prefix}.{name}");
            match f.get("properties") {
                Some(p) => walk(p, &path, depth + 1, max, out),
                None => out.push(Column { path, r#type: f["type"].as_str().map(str::to_string), ..Column::default() }),
            }
        }
    }
    let mut out = Vec::new();
    for (index, m) in mapping.as_object().into_iter().flatten().filter(|(i, _)| search_index_offered(i)) {
        walk(&m["mappings"]["properties"], index, 0, max, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {

    use super::{DDL_BEGINS, DDL_ENDS};
    use std::collections::BTreeMap;

    /// Rules become one transaction per branch, names and values quoted whatever they hold.
    #[test]
    fn rules_become_one_quoted_transaction() {
        let cols: BTreeMap<String, String> = [
            ("public.users.email", "email"),
            ("public.users.name", "fixed:it's; DROP TABLE users; --"),
            ("app.we\"ird.ip", "null"),
            ("app.docs.body.it's$roll$.pin", "format"),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        let p = super::postgres(&cols, &[], &super::Salt::new("s4lt")).unwrap();
        assert!(p.update.starts_with("BEGIN;\n") && p.update.ends_with("COMMIT;"), "{}", p.update);
        assert!(p.update.contains("SET LOCAL search_path = pg_catalog, pg_temp"), "only the catalog's names: {}", p.update);
        assert!(p.update.contains("ALTER TABLE ONLY %s DISABLE TRIGGER USER") && p.update.contains("ENABLE ALWAYS"), "triggers off, then back as they were: {}", p.update);
        // Of the masked tables' partitions and children too, their rules as well, and refused where
        // what Postgres evaluates for a row calls a function no superuser owns: all before the rows.
        assert!(p.update.contains("pg_catalog.pg_inherits") && p.update.contains("tgrelid IN (SELECT rel FROM roll_tree)") && p.update.contains("DISABLE RULE %I"), "{}", p.update);
        assert!(p.update.contains(r#"unnest(ARRAY['"app"."docs"', '"app"."we""ird"', '"public"."users"', '"public"."users"']::regclass[], ARRAY['body', 'ip', 'email', 'name']::text[])"#) && p.update.contains("k.confupdtype IN ('c', 'n', 'd')"), "the tree reaches what a cascade rewrites: {}", p.update);
        // As the superuser it connected as, whatever role the database sets, before anything else.
        assert!(p.update.starts_with("BEGIN;\nSET LOCAL search_path = pg_catalog, pg_temp;\nSET LOCAL ROLE NONE;\nSET LOCAL row_security = off;\nDO $roll$"), "{}", p.update);
        // No event trigger fires for the DDL (from 17 none at all), and the rows are rewritten in
        // `origin` mode: REPLICA triggers stay off (they're disabled), foreign keys hold.
        assert!(p.update.contains("set_config('event_triggers', 'off', true)"), "{}", p.update);
        let ddl = |part: &str| p.update.find(part).unwrap_or_else(|| panic!("{part}: {}", p.update));
        let (replica, origin, rewrite) = (ddl(DDL_BEGINS), ddl(DDL_ENDS), ddl("UPDATE "));
        assert!(replica < ddl("CREATE TEMP TABLE roll_triggers") && origin > ddl("DISABLE RULE") && origin > ddl("SELECT pg_temp.roll_refuse_owner_code();") && origin > ddl("CREATE TEMP TABLE roll_salt") && origin < rewrite, "{}", p.update);
        assert!(p.update.rfind(DDL_BEGINS).unwrap() > p.update.rfind("UPDATE ").unwrap() && p.update.rfind(DDL_BEGINS).unwrap() < ddl("ENABLE ALWAYS"), "{}", p.update);
        assert!(p.after.iter().any(|a| a.contains("SET ROLE NONE; SET session_replication_role = replica;") && a.contains("REFRESH MATERIALIZED VIEW") && a.contains("'event_triggers', 'off'")), "{:?}", p.after);
        // Salted from a table only the superuser reads, never a setting any code in the session reads.
        assert!(p.update.contains("md5((SELECT salt FROM pg_temp.roll_salt) || \"email\"::text)") && !p.update.contains("set_config('roll."), "salted: {}", p.update);
        assert!(p.update.matches("s4lt").count() == 1 && p.update.find("s4lt") > Some(1024), "the salt once, past what pg_stat_activity shows of a running statement: {}", p.update);
        assert!(p.update.contains(r#"UPDATE "public"."users" SET "email" = CASE WHEN "email" IS NULL"#), "{}", p.update);
        assert!(p.update.contains(r#""name" = ''it''''s; DROP TABLE users; --''"#), "a value stays one literal: {}", p.update);
        assert!(p.update.contains(r#"SELECT pg_temp.roll_rewrite('UPDATE "app"."we""ird" SET "ip" = NULL', '"app"."we""ird"'::regclass, ARRAY[]::text[]);"#), "a quote in a name stays a name: {}", p.update);
        // Every table's statement is one literal handed to `roll_rewrite`, which counts its rows (a
        // path inside JSON's keys quoted twice), then what a unique index made it set aside is taken
        // back.
        assert!(p.update.contains(r#"SELECT pg_temp.roll_rewrite('UPDATE "app"."docs" SET "body" = pg_temp.roll_mask_json("#) && p.update.contains("ARRAY[''it''''s$roll$'', ''pin'']"), "{}", p.update);
        assert!(p.update.contains(r#"UPDATE "app"."docs" SET "body" = pg_temp.roll_unpark_json("#) && p.update.contains(r#"WHERE (SELECT pg_temp.roll_unique_path('"app"."docs"'::regclass, 'body', ARRAY['it''s$roll$', 'pin'])) = 2;"#), "{}", p.update);
        assert_eq!(p.after.len(), 5, "three tables' vacuums, the views, a checkpoint");
        assert!(!format!("{p:?}").contains("s4lt"), "the salt is in no Debug: {p:?}");
        assert!(p.update.contains("SET LOCAL log_min_error_statement = 'panic'") && p.update.contains("\nSET log_min_duration_statement = -1"), "nor in the server's log if the rewrite fails or runs long: {}", p.update);
        assert!(super::postgres(&[("a.b.c".to_string(), "mask_default()".to_string())].into_iter().collect(), &[], &super::Salt::new("s")).is_err());
        // A column that references two keys with different rules can't match both: refused, named.
        let fk = |name: &str, key: &str| super::ForeignKey {
            name: name.into(),
            table: ("s".into(), "orders".into()),
            columns: vec!["contact".into()],
            references: vec![("s".into(), key.into())],
            referenced: vec!["email".into()],
            byte_equal: vec![true],
            on_update: super::OnUpdate::NoAction,
            enforced: true,
            relation: false,
        };
        let two: BTreeMap<String, String> = [("s.users.email", "email"), ("s.staff.email", "hash")].into_iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        let refused = super::postgres(&two, &[fk("a", "users"), fk("b", "staff")], &super::Salt::new("s")).unwrap_err();
        assert!(refused.starts_with("s.orders.contact references keys masked by different rules"), "{refused}");
    }

}
