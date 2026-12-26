//! Who a session acts as: the parameters `role` and `session_authorization`, and `is_superuser`, which
//! follows them.
//!
//! They are rights, so what sets them has to have been checked (check_role, check_session_authorization).
//! `Settings` refuses the three by name on every way in, and takes them as an `Allowed` only
//! (`Settings::act_as`), which nothing but `SessionState::allow` makes: a way in without the check doesn't
//! compile, and one that passes a user's words along (`set_config`, a SET clause) fails.
//!
//! Likewise a parameter only superusers may set: every setter takes whether the caller may
//! (`SessionState::may_set`), which asks the role in force and not `is_superuser`: that is what the session
//! was told, a SECURITY DEFINER function's owner is another.

use super::state::SessionState;
use crate::catalog::Catalog;
use crate::error::{Error, Result, code};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Identity {
    Role,
    SessionAuthorization,
}

impl Identity {
    pub fn named(name: &str) -> Option<Identity> {
        if name.eq_ignore_ascii_case("role") {
            Some(Identity::Role)
        } else if name.eq_ignore_ascii_case("session_authorization") {
            Some(Identity::SessionAuthorization)
        } else {
            None
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Identity::Role => "role",
            Identity::SessionAuthorization => "session_authorization",
        }
    }

    fn what(self) -> &'static str {
        match self {
            Identity::Role => "role",
            Identity::SessionAuthorization => "session authorization",
        }
    }
}

/// `role` or `session_authorization` as `Settings` keeps it, what it goes back to included: the role by its
/// oid (one renamed since is still it, one made since with its name isn't) and whether it was a superuser;
/// None: no role ("none").
pub(super) struct Kept<'a> {
    pub name: &'a str,
    pub role: Option<(u32, bool)>,
}

impl<'a> Kept<'a> {
    pub fn text(&self) -> String {
        match self.role {
            Some((oid, superuser)) => format!("{}\0{oid}\0{superuser}", self.name),
            None => self.name.to_string(),
        }
    }

    pub fn read(text: &'a str) -> Kept<'a> {
        let mut parts = text.split('\0');
        let name = parts.next().unwrap_or_default();
        let role = parts.next().and_then(|o| o.parse().ok()).map(|oid| (oid, parts.next() == Some("true")));
        Kept { name, role }
    }
}

/// Whether settings set `name` only as an `Allowed`.
pub fn guarded(name: &str) -> bool {
    Identity::named(name).is_some() || name.eq_ignore_ascii_case("is_superuser")
}

/// A value of `role` or `session_authorization` the session may take. `SessionState::allow` alone makes one.
#[derive(Debug)]
pub struct Allowed {
    identity: Identity,
    /// The value (None: the one RESET goes back to), and the role it is.
    value: Option<(String, Option<u32>)>,
    /// Whether the session then acts as a superuser.
    superuser: bool,
}

impl Allowed {
    pub(super) fn into_parts(self) -> (Identity, Option<(String, Option<u32>)>, bool) {
        (self.identity, self.value, self.superuser)
    }
}

/// Why a value is refused.
enum Refused {
    NoRole(String),
    Denied(Identity, String),
}

impl Refused {
    fn error(self) -> Error {
        let e = match self {
            Refused::NoRole(name) => Error::new(code::INVALID_PARAMETER_VALUE, format!("role \"{name}\" does not exist")),
            Refused::Denied(i, name) => {
                Error::new(code::INSUFFICIENT_PRIVILEGE, format!("permission denied to set {} \"{name}\"", i.what()))
            }
        };
        e.routine("call_string_check_hook")
    }

    /// What a value only stored is told (PGC_S_TEST: a function's SET clause, ALTER ROLE ... SET).
    fn notice(self) -> Error {
        match self {
            Refused::NoRole(name) => {
                let mut n = super::notice(format!("role \"{name}\" does not exist"));
                n.code = code::UNDEFINED_OBJECT;
                n
            }
            Refused::Denied(i, name) => {
                let mut n = super::notice(format!("permission will be denied to set {} \"{name}\"", i.what()));
                n.code = code::INSUFFICIENT_PRIVILEGE;
                n
            }
        }
    }
}

impl SessionState {
    /// `value` of `identity` (None: RESET), if the session may take it. `definer`: it is a SET clause of a
    /// SECURITY DEFINER function, which is its owner by then.
    pub fn allow(&self, cat: &Catalog, identity: Identity, value: Option<&str>, definer: bool) -> Result<Allowed> {
        self.not_within(identity, definer)?;
        self.checked(cat, identity, value).map_err(Refused::error)
    }

    /// As `allow`, for a value that is only stored: the NOTICE it gets when it would be refused.
    pub fn refusal(&self, cat: &Catalog, identity: Identity, value: &str) -> Result<Option<Error>> {
        self.not_within(identity, false)?;
        Ok(self.checked(cat, identity, Some(value)).err().map(Refused::notice))
    }

    /// GUC_NOT_WHILE_SEC_REST: refused there, whatever the value.
    fn not_within(&self, identity: Identity, definer: bool) -> Result<()> {
        let within = if definer || self.definer.borrow().len() > self.sro.get() as usize {
            "security-definer function"
        } else if self.sro.get() > 0 || self.settings.borrow().is_restricted() {
            "security-restricted operation"
        } else {
            return Ok(());
        };
        Err(Error::new(
            code::INSUFFICIENT_PRIVILEGE,
            format!("cannot set parameter \"{}\" within {within}", identity.name()),
        ))
    }

    fn checked(&self, cat: &Catalog, identity: Identity, value: Option<&str>) -> std::result::Result<Allowed, Refused> {
        let value = value.map(super::settings::as_name);
        let find = |name: &str| cat.role_by_name(name).ok_or_else(|| Refused::NoRole(name.to_string()));
        let (value, acts_as) = match (identity, value) {
            (Identity::Role, Some(v)) if v == "none" => (Some((v, None)), self.session_role(cat)),
            (Identity::Role, Some(v)) => {
                let oid = find(&v)?.oid;
                if !cat.can_set_role(self.session_role(cat), oid) {
                    return Err(Refused::Denied(identity, v));
                }
                (Some((v, Some(oid))), oid)
            }
            // (Whom the login names, not whom the session has become.)
            (Identity::SessionAuthorization, Some(v)) => {
                let oid = find(&v)?.oid;
                if oid != self.user_oid && !cat.is_superuser(self.user_oid) {
                    return Err(Refused::Denied(identity, v));
                }
                (Some((v, Some(oid))), oid)
            }
            // (What RESET goes back to was checked when it was set. That of session_authorization resets
            // role too.)
            (_, None) => {
                let st = self.settings.borrow();
                let session = match identity {
                    Identity::Role => self.session_role(cat),
                    Identity::SessionAuthorization => st.reset_identity(Identity::SessionAuthorization).unwrap_or(self.user_oid),
                };
                (None, st.reset_identity(Identity::Role).unwrap_or(session))
            }
        };
        Ok(Allowed { identity, value, superuser: cat.is_superuser(acts_as) })
    }

    /// Whether the role in force may set a parameter that is superusers' to set: as one, or by GRANT SET ON
    /// PARAMETER.
    pub fn may_set(&self, cat: &Catalog, name: &str) -> bool {
        self.is_superuser(cat) || self.parameter_granted(cat, name, crate::catalog::acl::SET)
    }

    /// Whether the role in force may take a stored setting of `name` away (GUCArrayDelete's check).
    pub fn may_unset(&self, cat: &Catalog, name: &str) -> Result<()> {
        if let Some(identity) = Identity::named(name) {
            self.not_within(identity, false)?;
        }
        self.settings.borrow().check_unset(name, self.may_set(cat, name))
    }

    /// superuser(): whether the role in force is one.
    pub fn is_superuser(&self, cat: &Catalog) -> bool {
        cat.is_superuser(self.current_role(cat))
    }

    /// Whether the role in force holds `privilege` on a parameter (pg_parameter_acl).
    pub fn parameter_granted(&self, cat: &Catalog, name: &str, privilege: u32) -> bool {
        let name = name.to_ascii_lowercase();
        cat.parameters.iter().find(|p| p.1 == name).is_some_and(|p| {
            let (role, db_owner) = (self.current_role(cat), self.db_owner(cat));
            cat.obj_mask(crate::catalog::acl::ObjKind::Parameter, p.0, role, db_owner).0 & privilege != 0
        })
    }
}
