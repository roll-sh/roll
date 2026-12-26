//! MySQL's privileges: the static ones as a set of bits, the dynamic ones by name.

use serde::{Deserialize, Serialize};
use std::ops::{BitAnd, BitOr, BitOrAssign, Sub, SubAssign};

/// Static privileges, and GRANT OPTION as one of them. The bits are stored: their order is
/// SHOW GRANTS'.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Privileges(u32);

/// By bit. After each its column of `mysql.user`, and its line in SHOW PRIVILEGES.
const STATIC: [(&str, &str, &str, &str, &str); 32] = [
    ("SELECT", "Select_priv", "Select", "Tables", "To retrieve rows from table"),
    ("INSERT", "Insert_priv", "Insert", "Tables", "To insert data into tables"),
    ("UPDATE", "Update_priv", "Update", "Tables", "To update existing rows"),
    ("DELETE", "Delete_priv", "Delete", "Tables", "To delete existing rows"),
    ("CREATE", "Create_priv", "Create", "Databases,Tables,Indexes", "To create new databases and tables"),
    ("DROP", "Drop_priv", "Drop", "Databases,Tables", "To drop databases, tables, and views"),
    ("RELOAD", "Reload_priv", "Reload", "Server Admin", "To reload or refresh tables, logs and privileges"),
    ("SHUTDOWN", "Shutdown_priv", "Shutdown", "Server Admin", "To shut down the server"),
    ("PROCESS", "Process_priv", "Process", "Server Admin", "To view the plain text of currently executing queries"),
    ("FILE", "File_priv", "File", "File access on server", "To read and write files on the server"),
    ("REFERENCES", "References_priv", "References", "Databases,Tables", "To have references on tables"),
    ("INDEX", "Index_priv", "Index", "Tables", "To create or drop indexes"),
    ("ALTER", "Alter_priv", "Alter", "Tables", "To alter the table"),
    ("SHOW DATABASES", "Show_db_priv", "Show databases", "Server Admin", "To see all databases with SHOW DATABASES"),
    ("SUPER", "Super_priv", "Super", "Server Admin", "To use KILL thread, SET GLOBAL, CHANGE REPLICATION SOURCE, etc."),
    ("CREATE TEMPORARY TABLES", "Create_tmp_table_priv", "Create temporary tables", "Databases", "To use CREATE TEMPORARY TABLE"),
    ("LOCK TABLES", "Lock_tables_priv", "Lock tables", "Databases", "To use LOCK TABLES (together with SELECT privilege)"),
    ("EXECUTE", "Execute_priv", "Execute", "Functions,Procedures", "To execute stored routines"),
    ("REPLICATION SLAVE", "Repl_slave_priv", "Replication slave", "Server Admin", "To read binary log events from the master"),
    ("REPLICATION CLIENT", "Repl_client_priv", "Replication client", "Server Admin", "To ask where the slave or master servers are"),
    ("CREATE VIEW", "Create_view_priv", "Create view", "Tables", "To create new views"),
    ("SHOW VIEW", "Show_view_priv", "Show view", "Tables", "To see views with SHOW CREATE VIEW"),
    ("CREATE ROUTINE", "Create_routine_priv", "Create routine", "Databases", "To use CREATE FUNCTION/PROCEDURE"),
    ("ALTER ROUTINE", "Alter_routine_priv", "Alter routine", "Functions,Procedures", "To alter or drop stored functions/procedures"),
    ("CREATE USER", "Create_user_priv", "Create user", "Server Admin", "To create new users"),
    ("EVENT", "Event_priv", "Event", "Server Admin", "To create, alter, drop and execute events"),
    ("TRIGGER", "Trigger_priv", "Trigger", "Tables", "To use triggers"),
    ("CREATE TABLESPACE", "Create_tablespace_priv", "Create tablespace", "Server Admin", "To create/alter/drop tablespaces"),
    ("CREATE ROLE", "Create_role_priv", "Create role", "Server Admin", "To create new roles"),
    ("DROP ROLE", "Drop_role_priv", "Drop role", "Server Admin", "To drop roles"),
    ("GRANT OPTION", "Grant_priv", "Grant option", "Databases,Tables,Functions,Procedures", "To give to other users those privileges you possess"),
    // Not one that an account has: it names the row of `proxies_priv`.
    ("PROXY", "", "Proxy", "Server Admin", "To make proxy user possible"),
];

/// The dynamic privileges of an 8.4 server without plugins, in SHOW GRANTS' order.
pub const DYNAMIC: [&str; 40] = [
    "ALLOW_NONEXISTENT_DEFINER", "APPLICATION_PASSWORD_ADMIN", "AUDIT_ABORT_EXEMPT", "AUDIT_ADMIN", "AUTHENTICATION_POLICY_ADMIN",
    "BACKUP_ADMIN", "BINLOG_ADMIN", "BINLOG_ENCRYPTION_ADMIN", "CLONE_ADMIN", "CONNECTION_ADMIN", "ENCRYPTION_KEY_ADMIN",
    "FIREWALL_EXEMPT", "FLUSH_OPTIMIZER_COSTS", "FLUSH_PRIVILEGES", "FLUSH_STATUS", "FLUSH_TABLES", "FLUSH_USER_RESOURCES",
    "GROUP_REPLICATION_ADMIN", "GROUP_REPLICATION_STREAM", "INNODB_REDO_LOG_ARCHIVE", "INNODB_REDO_LOG_ENABLE",
    "OPTIMIZE_LOCAL_TABLE", "PASSWORDLESS_USER_ADMIN", "PERSIST_RO_VARIABLES_ADMIN", "REPLICATION_APPLIER",
    "REPLICATION_SLAVE_ADMIN", "RESOURCE_GROUP_ADMIN", "RESOURCE_GROUP_USER", "ROLE_ADMIN", "SENSITIVE_VARIABLES_OBSERVER",
    "SERVICE_CONNECTION_ADMIN", "SESSION_VARIABLES_ADMIN", "SET_ANY_DEFINER", "SHOW_ROUTINE", "SYSTEM_USER",
    "SYSTEM_VARIABLES_ADMIN", "TABLE_ENCRYPTION_ADMIN", "TELEMETRY_LOG_ADMIN", "TRANSACTION_GTID_TAG", "XA_RECOVER_ADMIN",
];

impl Privileges {
    pub const NONE: Privileges = Privileges(0);
    pub const SELECT: Privileges = Privileges(1);
    pub const INSERT: Privileges = Privileges(1 << 1);
    pub const UPDATE: Privileges = Privileges(1 << 2);
    pub const DELETE: Privileges = Privileges(1 << 3);
    pub const CREATE: Privileges = Privileges(1 << 4);
    pub const DROP: Privileges = Privileges(1 << 5);
    pub const SHUTDOWN: Privileges = Privileges(1 << 7);
    pub const PROCESS: Privileges = Privileges(1 << 8);
    pub const FILE: Privileges = Privileges(1 << 9);
    pub const REFERENCES: Privileges = Privileges(1 << 10);
    pub const INDEX: Privileges = Privileges(1 << 11);
    pub const ALTER: Privileges = Privileges(1 << 12);
    pub const SHOW_DATABASES: Privileges = Privileges(1 << 13);
    pub const SUPER: Privileges = Privileges(1 << 14);
    pub const CREATE_TEMPORARY: Privileges = Privileges(1 << 15);
    pub const LOCK_TABLES: Privileges = Privileges(1 << 16);
    pub const EXECUTE: Privileges = Privileges(1 << 17);
    pub const REPLICATION: Privileges = Privileges(1 << 18 | 1 << 19);
    pub const CREATE_VIEW: Privileges = Privileges(1 << 20);
    pub const SHOW_VIEW: Privileges = Privileges(1 << 21);
    pub const CREATE_ROUTINE: Privileges = Privileges(1 << 22);
    pub const ALTER_ROUTINE: Privileges = Privileges(1 << 23);
    pub const CREATE_USER: Privileges = Privileges(1 << 24);
    pub const EVENT: Privileges = Privileges(1 << 25);
    pub const TRIGGER: Privileges = Privileges(1 << 26);
    pub const CREATE_TABLESPACE: Privileges = Privileges(1 << 27);
    pub const GRANT: Privileges = Privileges(1 << 30);

    /// What there is at each level, GRANT OPTION left out.
    pub const GLOBAL: Privileges = Privileges((1 << 30) - 1);
    pub const OF_SCHEMA: Privileges = Privileges(
        Self::OF_TABLE.0 | Self::CREATE_TEMPORARY.0 | Self::LOCK_TABLES.0 | Self::OF_ROUTINE.0 | Self::CREATE_ROUTINE.0 | Self::EVENT.0,
    );
    pub const OF_TABLE: Privileges = Privileges(
        Self::OF_COLUMN.0 | Self::DELETE.0 | Self::CREATE.0 | Self::DROP.0 | Self::INDEX.0 | Self::ALTER.0 | Self::CREATE_VIEW.0 | Self::SHOW_VIEW.0 | Self::TRIGGER.0,
    );
    pub const OF_COLUMN: Privileges = Privileges(Self::SELECT.0 | Self::INSERT.0 | Self::UPDATE.0 | Self::REFERENCES.0);
    /// What there is to do with rows.
    pub const DATA: Privileges = Privileges(Self::SELECT.0 | Self::INSERT.0 | Self::UPDATE.0 | Self::DELETE.0);
    pub const OF_ROUTINE: Privileges = Privileges(Self::EXECUTE.0 | Self::ALTER_ROUTINE.0);

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// All of them.
    pub fn has(self, all: Privileges) -> bool {
        self.0 & all.0 == all.0
    }

    /// By the name GRANT gives it.
    pub fn named(name: &str) -> Option<Privileges> {
        STATIC[..31].iter().position(|s| s.0 == name).map(|at| Privileges(1 << at))
    }

    /// By its column in `mysql.user` and `mysql.db`.
    pub fn of_column(column: &str) -> Option<Privileges> {
        STATIC[..31].iter().position(|s| s.1.eq_ignore_ascii_case(column)).map(|at| Privileges(1 << at))
    }

    pub fn each(self) -> impl Iterator<Item = Privileges> {
        (0..31).map(|at| Privileges(1 << at)).filter(move |p| self.has(*p))
    }

    pub fn names(self) -> impl Iterator<Item = &'static str> {
        (0..31).filter(move |at| self.0 >> at & 1 == 1).map(|at| STATIC[at].0)
    }

    /// `SELECT, INSERT`, as 1142 says them.
    pub fn text(self) -> String {
        self.names().map(|n| if n == "GRANT OPTION" { "GRANT" } else { n }).collect::<Vec<_>>().join(", ")
    }

    /// `Select,Create View,Grant`: the value of a SET column in `mysql.tables_priv` and its like.
    pub fn members(self) -> String {
        self.names().map(|n| match n {
            "GRANT OPTION" => "Grant",
            "CREATE VIEW" => "Create View",
            "ALTER ROUTINE" => "Alter Routine",
            n => STATIC.iter().find(|s| s.0 == n).map_or(n, |s| s.2),
        }).collect::<Vec<_>>().join(",")
    }
}

impl BitOr for Privileges {
    type Output = Privileges;
    fn bitor(self, o: Privileges) -> Privileges {
        Privileges(self.0 | o.0)
    }
}

impl BitOrAssign for Privileges {
    fn bitor_assign(&mut self, o: Privileges) {
        self.0 |= o.0;
    }
}

impl BitAnd for Privileges {
    type Output = Privileges;
    fn bitand(self, o: Privileges) -> Privileges {
        Privileges(self.0 & o.0)
    }
}

/// Those that the other hasn't got.
impl Sub for Privileges {
    type Output = Privileges;
    fn sub(self, o: Privileges) -> Privileges {
        Privileges(self.0 & !o.0)
    }
}

impl SubAssign for Privileges {
    fn sub_assign(&mut self, o: Privileges) {
        *self = *self - o;
    }
}

/// SHOW PRIVILEGES: name, where it applies, what it is for.
pub fn all() -> Vec<[&'static str; 3]> {
    const ORDER: [&str; 33] = [
        "Alter", "Alter routine", "Create", "Create routine", "Create role", "Create temporary tables", "Create view", "Create user", "Delete", "Drop",
        "Drop role", "Event", "Execute", "File", "Grant option", "Index", "Insert", "Lock tables", "Process", "Proxy", "References", "Reload",
        "Replication client", "Replication slave", "Select", "Show databases", "Show view", "Shutdown", "Super", "Trigger", "Create tablespace", "Update", "Usage",
    ];
    let of = |name: &'static str| STATIC.iter().find(|s| s.2 == name).map_or(["Usage", "Server Admin", "No privileges - allow connect only"], |s| [s.2, s.3, s.4]);
    ORDER.into_iter().map(of).chain(DYNAMIC.iter().map(|d| [*d, "Server Admin", ""])).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_privileges_bit_is_the_place_of_its_name() {
        for (p, name) in [
            (Privileges::SELECT, "SELECT"), (Privileges::DROP, "DROP"), (Privileges::FILE, "FILE"), (Privileges::ALTER, "ALTER"), (Privileges::SUPER, "SUPER"),
            (Privileges::LOCK_TABLES, "LOCK TABLES"), (Privileges::CREATE_VIEW, "CREATE VIEW"), (Privileges::ALTER_ROUTINE, "ALTER ROUTINE"),
            (Privileges::CREATE_USER, "CREATE USER"), (Privileges::TRIGGER, "TRIGGER"), (Privileges::CREATE_TABLESPACE, "CREATE TABLESPACE"), (Privileges::GRANT, "GRANT OPTION"),
            (Privileges::SHUTDOWN, "SHUTDOWN"), (Privileges::PROCESS, "PROCESS"), (Privileges::EXECUTE, "EXECUTE"), (Privileges::EVENT, "EVENT"),
        ] {
            assert_eq!(p.names().collect::<Vec<_>>(), [name]);
            assert_eq!(Privileges::named(name), Some(p));
        }
        assert_eq!(Privileges::REPLICATION.text(), "REPLICATION SLAVE, REPLICATION CLIENT");
        assert_eq!(Privileges::GLOBAL.names().last(), Some("DROP ROLE"));
        assert!(DYNAMIC.is_sorted());
    }
}
