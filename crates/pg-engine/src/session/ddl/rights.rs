//! Who may change an object: ALTER .. RENAME, SET SCHEMA and OWNER TO, COMMENT and DROP.
//!
//! These commands take every kind of object, an arm each, and an arm that forgets to ask lets any login
//! rename a schema and put its own in its place. So the commands end in a `Done`, and DROP deletes
//! `Droppable`s, which only a `Checked` makes; and that only the checks here make. An arm without one
//! doesn't compile, and a kind without an arm is an error.

use super::Ddl;
use crate::catalog::Table;
use crate::catalog::acl;
use crate::error::{Error, Result, code};

/// The session's role was found to have the right to what follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Checked(());

impl Checked {
    /// The command's tag, the change made.
    pub(super) fn done(self, tag: impl Into<String>) -> Done {
        Done(tag.into())
    }

    pub(super) fn drops(self, class: u32, oid: u32) -> Droppable {
        Droppable((class, oid, 0))
    }
}

/// An ALTER or COMMENT that ran.
#[derive(Debug)]
pub(super) struct Done(String);

impl Done {
    /// One that changed nothing: IF EXISTS found nothing, or the object is as asked for already.
    pub(super) fn unchanged(tag: impl Into<String>) -> Done {
        Done(tag.into())
    }

    pub(super) fn tag(self) -> String {
        self.0
    }
}

/// An object (class, oid, 0) the role may drop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Droppable((u32, u32, i32));

impl Droppable {
    pub(super) fn address(self) -> (u32, u32, i32) {
        self.0
    }

    /// The right it was made by.
    pub(super) fn checked(self) -> Checked {
        Checked(())
    }
}

/// The command's own copy of a table whose owner the role was found to be. ALTER TABLE's subcommands take one, so
/// that one which recurses to the children (each may be somebody else's) asks for each of them.
#[derive(Clone, Debug)]
pub(super) struct Mine(Table);

impl Mine {
    /// The table changed by `f`, which gives the same one back.
    pub(super) fn change(self, f: impl FnOnce(Table) -> Result<Table>) -> Result<Mine> {
        let oid = self.0.oid;
        let t = f(self.0)?;
        debug_assert_eq!(t.oid, oid);
        Ok(Mine(t))
    }

    pub(super) fn into_table(self) -> Table {
        self.0
    }
}

impl std::ops::Deref for Mine {
    type Target = Table;
    fn deref(&self) -> &Table {
        &self.0
    }
}

impl std::ops::DerefMut for Mine {
    fn deref_mut(&mut self) -> &mut Table {
        &mut self.0
    }
}

fn denied(message: impl Into<String>) -> Error {
    Error::new(code::INSUFFICIENT_PRIVILEGE, message.into())
}

impl Ddl<'_, '_> {
    /// object_ownercheck: the current user has the privileges of the object's owner.
    pub(super) fn require_owner(&self, owner: u32, what: &str, name: &str) -> Result<Checked> {
        if self.cat.has_privs_of_role(self.me(), owner, self.db_owner()) {
            return Ok(Checked(()));
        }
        Err(denied(format!("must be owner of {what} {name}")))
    }

    /// Ownership of an object or of its schema: what DROP needs (RemoveObjects), of an object whose own
    /// catalog has a schema. (A trigger's, rule's or policy's hasn't: they take the table's owner.)
    pub(super) fn require_owner_or_schema(&self, owner: u32, schema: u32, what: &str, name: &str) -> Result<Checked> {
        if let Some(s) = self.cat.schemas.get(&schema)
            && self.cat.has_privs_of_role(self.me(), s.owner, self.db_owner())
        {
            return Ok(Checked(()));
        }
        self.require_owner(owner, what, name)
    }

    /// Ownership of a relation (an index's table), or of its schema: what DROP needs.
    pub(super) fn require_rel_owner_or_schema(&self, oid: u32, what: &str, name: &str) -> Result<Checked> {
        let Some((owner, _)) = self.cat.rel_owner(oid) else {
            return self.require_superuser(format!("must be owner of {what} {name}"));
        };
        self.require_owner_or_schema(owner, self.rel_schema(oid).unwrap_or(0), what, name)
    }

    /// Ownership of a relation (an index's table): what ALTER, RENAME, … need.
    pub(super) fn require_rel_owner(&self, oid: u32, what: &str, name: &str) -> Result<Checked> {
        match self.cat.rel_owner(oid) {
            Some((owner, _)) => self.require_owner(owner, what, name),
            None => self.require_superuser(format!("must be owner of {what} {name}")),
        }
    }

    /// ATSimplePermissions: the table, once the role is found to own it.
    pub(super) fn mine(&self, t: &Table) -> Result<Mine> {
        self.require_owner(t.owner, if t.is_foreign() { "foreign table" } else { "table" }, &t.name)?;
        Ok(Mine(t.clone()))
    }

    /// Ownership of a type, named as aclcheck_error_type does (a domain is a type there).
    pub(super) fn require_type_owner(&self, oid: u32) -> Result<Checked> {
        // (An array type's element is named.)
        let text = self.type_text(oid);
        self.require_owner(self.type_owner(oid), "type", text.strip_suffix("[]").unwrap_or(&text))
    }

    /// Ownership of a type or of its schema: what DROP needs.
    pub(super) fn require_type_owner_or_schema(&self, oid: u32) -> Result<Checked> {
        match self.cat.user_type_name(oid).and_then(|(schema, ..)| self.cat.schemas.get(&schema)) {
            Some(s) if self.cat.has_privs_of_role(self.me(), s.owner, self.db_owner()) => Ok(Checked(())),
            _ => self.require_type_owner(oid),
        }
    }

    /// ALTER DOMAIN of a type of another kind.
    pub(super) fn require_domain(&self, kind: pg_query::protobuf::ObjectType, oid: u32) -> Result<()> {
        if kind == pg_query::protobuf::ObjectType::ObjectDomain && !self.cat.domains.contains_key(&oid) {
            return Err(Error::new(code::WRONG_OBJECT_TYPE, format!("{} is not a domain", self.type_text(oid))));
        }
        Ok(())
    }

    /// superuser(), or `message`.
    pub(super) fn require_superuser(&self, message: impl Into<String>) -> Result<Checked> {
        if self.is_superuser() { Ok(Checked(())) } else { Err(denied(message)) }
    }

    /// RangeVarCallbackForAlterRelation for RENAME: the relation's owner, with CREATE on its schema.
    pub(super) fn may_rename_rel(&self, r: &crate::catalog::Relation, name: &str) -> Result<Checked> {
        let owner = self.require_rel_owner(r.oid(), r.kind_name(), name)?;
        self.require_schema_create(self.rel_schema(r.oid()).unwrap_or(0))?;
        Ok(owner)
    }

    /// AlterObjectRename_internal: the owner, with CREATE on the object's schema when it has one.
    pub(super) fn may_rename(&self, owner: u32, schema: Option<u32>, what: &str, name: &str) -> Result<Checked> {
        let owns = self.require_owner(owner, what, name)?;
        if let Some(s) = schema {
            self.require_schema_create(s)?;
        }
        Ok(owns)
    }

    /// RenameSchema and AlterSchemaOwner_internal ask for CREATE on the database besides.
    pub(super) fn may_rename_schema(&self, s: &crate::catalog::Schema) -> Result<Checked> {
        let owns = self.require_owner(s.owner, "schema", &s.name)?;
        self.require_database_priv(acl::CREATE)?;
        Ok(owns)
    }

    /// RenameDatabase: its owner, with CREATEDB.
    pub(super) fn may_rename_database(&self, owner: u32, name: &str) -> Result<Checked> {
        let owns = self.require_owner(owner, "database", name)?;
        if !self.may_create_db() {
            return Err(denied("permission denied to rename database"));
        }
        Ok(owns)
    }

    /// have_createdb_privilege.
    pub(super) fn may_create_db(&self) -> bool {
        self.is_superuser() || self.cat.roles.get(&self.me()).is_some_and(|r| r.create_db)
    }

    /// RenameRole.
    pub(super) fn may_rename_role(&self, r: &crate::catalog::Role) -> Result<Checked> {
        let me = self.me();
        let refused = |why: String| Err(denied("permission denied to rename role").detail(why));
        if r.superuser {
            if !self.cat.is_superuser(me) {
                return refused("Only roles with the SUPERUSER attribute may rename roles with the SUPERUSER attribute.".into());
            }
        } else if !self.cat.roles.get(&me).is_some_and(|x| x.create_role || x.superuser) || !self.is_admin_of_role(me, r.oid) {
            return refused(format!(
                "Only roles with the CREATEROLE attribute and the ADMIN option on role \"{}\" may rename this role.",
                r.name
            ));
        }
        Ok(Checked(()))
    }

    /// check_object_ownership of a role, for COMMENT: superusers' by superusers, another's by CREATEROLE users
    /// with ADMIN OPTION on it.
    pub(super) fn may_comment_role(&self, role: u32) -> Result<Checked> {
        let me = self.me();
        let refused = |why: String| Err(denied("permission denied").detail(why));
        if self.cat.is_superuser(role) {
            if !self.cat.is_superuser(me) {
                return refused("The current user must have the SUPERUSER attribute.".into());
            }
        } else if !self.cat.roles.get(&me).is_some_and(|r| r.create_role || r.superuser) {
            return refused("The current user must have the CREATEROLE attribute.".into());
        } else if !self.is_admin_of_role(me, role) {
            return refused(format!("The current user must have the ADMIN option on role \"{}\".", self.role_name(role)));
        }
        Ok(Checked(()))
    }

    /// AlterObjectOwner_internal: the owner, who can SET ROLE to the new one, which has CREATE on the object's
    /// schema.
    pub(super) fn may_give(&self, owner: u32, new: u32, schema: Option<u32>, what: &str, name: &str) -> Result<Checked> {
        let owns = self.require_owner(owner, what, name)?;
        self.check_new_owner(new, schema)?;
        Ok(owns)
    }

    /// LookupCreationNamespace. (0: the session's own temporary schema, not made yet, which nothing moves to.)
    pub(super) fn schema_to_create_in(&self, name: &str) -> Result<u32> {
        if name == "pg_temp" && self.cat.schema_unchecked(name).is_none_or(|s| !self.own_temp(s.oid)) {
            self.require_temp()?;
            return Ok(0);
        }
        let schema = self.schema_named(name)?;
        self.require_schema_create(schema)?;
        Ok(schema)
    }

    /// ALTER .. SET SCHEMA (LookupCreationNamespace, then AlterObjectNamespace_internal): CREATE on the new
    /// schema first; None when the object, of schema `from`, is there already, whoever asks; then `owns`.
    pub(super) fn may_move(&self, from: u32, to: &str, owns: impl FnOnce(&Self) -> Result<Checked>) -> Result<Option<(u32, Checked)>> {
        let schema = self.schema_to_create_in(to)?;
        if schema == from {
            return Ok(None);
        }
        self.check_set_namespace(from, schema)?;
        Ok(Some((schema, owns(self)?)))
    }
}
