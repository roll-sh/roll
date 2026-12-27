//! Users, roles, GRANT and REVOKE.

use super::*;

/// Names no role can have unquoted: they begin a privilege, or say NONE.
const NO_ROLES: &[Kw] = &[
    Kw::EVENT, Kw::EXECUTE, Kw::FILE, Kw::NONE, Kw::PROCESS, Kw::PROXY, Kw::RELOAD, Kw::REPLICATION, Kw::RESOURCE,
    Kw::RESTART, Kw::SHUTDOWN, Kw::SUPER,
];

/// The static privileges, by their words.
const PRIVILEGES: &[(&[Kw], &str)] = &[
    (&[Kw::ALTER, Kw::ROUTINE], "ALTER ROUTINE"),
    (&[Kw::ALTER], "ALTER"),
    (&[Kw::CREATE, Kw::ROLE], "CREATE ROLE"),
    (&[Kw::CREATE, Kw::ROUTINE], "CREATE ROUTINE"),
    (&[Kw::CREATE, Kw::TABLESPACE], "CREATE TABLESPACE"),
    (&[Kw::CREATE, Kw::TEMPORARY, Kw::TABLES], "CREATE TEMPORARY TABLES"),
    (&[Kw::CREATE, Kw::USER], "CREATE USER"),
    (&[Kw::CREATE, Kw::VIEW], "CREATE VIEW"),
    (&[Kw::CREATE], "CREATE"),
    (&[Kw::DELETE], "DELETE"),
    (&[Kw::DROP, Kw::ROLE], "DROP ROLE"),
    (&[Kw::DROP], "DROP"),
    (&[Kw::EVENT], "EVENT"),
    (&[Kw::EXECUTE], "EXECUTE"),
    (&[Kw::FILE], "FILE"),
    (&[Kw::GRANT, Kw::OPTION], "GRANT OPTION"),
    (&[Kw::INDEX], "INDEX"),
    (&[Kw::INSERT], "INSERT"),
    (&[Kw::LOCK, Kw::TABLES], "LOCK TABLES"),
    (&[Kw::PROCESS], "PROCESS"),
    (&[Kw::REFERENCES], "REFERENCES"),
    (&[Kw::RELOAD], "RELOAD"),
    (&[Kw::REPLICATION, Kw::CLIENT], "REPLICATION CLIENT"),
    (&[Kw::REPLICATION, Kw::SLAVE], "REPLICATION SLAVE"),
    (&[Kw::SELECT], "SELECT"),
    (&[Kw::SHOW, Kw::DATABASES], "SHOW DATABASES"),
    (&[Kw::SHOW, Kw::VIEW], "SHOW VIEW"),
    (&[Kw::SHUTDOWN], "SHUTDOWN"),
    (&[Kw::SUPER], "SUPER"),
    (&[Kw::TRIGGER], "TRIGGER"),
    (&[Kw::UPDATE], "UPDATE"),
    (&[Kw::USAGE], "USAGE"),
];

/// One thing GRANT and REVOKE name first: a privilege, or a role.
enum Granted {
    /// And where it stands.
    Privilege(Privilege, usize),
    /// A dynamic privilege or a role: what comes after tells.
    Name(Account),
}

impl Parser<'_> {
    /// `'user'@'host'`, `CURRENT_USER`.
    pub fn account(&mut self) -> Res<Account> {
        if self.eat_kw(Kw::CURRENT_USER) {
            if self.eat(Tok::LParen) {
                self.expect(Tok::RParen)?;
            }
            return Ok(Account::Current);
        }
        let start = self.tok.start;
        let user = self.ident_or_text()?.name;
        let host = if self.at(Tok::UserVar) { Some(self.user_var()?.name) } else { None };
        // Hosts are compared without case; the server keeps them in lower case.
        let host = host.map(|h| h.to_ascii_lowercase());
        Ok(Account::Named { user, host, span: self.since(start) })
    }

    pub fn role(&mut self) -> Res<Account> {
        if self.at_any(NO_ROLES) || self.at_kw(Kw::CURRENT_USER) { Err(self.error()) } else { self.account() }
    }

    pub fn create_user(&mut self) -> Res<StatementKind> {
        let if_not_exists = self.if_not_exists()?;
        let users = self.list(|p| p.user_spec(false))?;
        let default_roles =
            if self.eat_kws(&[Kw::DEFAULT, Kw::ROLE])? { self.list(Self::role)? } else { Vec::new() };
        let options = self.user_options()?;
        Ok(StatementKind::CreateUser(Box::new(CreateUser { if_not_exists, users, default_roles, options })))
    }

    pub fn alter_user(&mut self) -> Res<StatementKind> {
        let if_exists = self.if_exists()?;
        // `USER()` is who asks.
        if self.at_kw(Kw::USER) && self.peek(1) == Tok::LParen {
            self.advance();
            self.args(0, 0)?;
            let mut spec = UserSpec { account: Account::Current, auth: Vec::new(), discard_old: false };
            self.user_auth(&mut spec, true)?;
            let alter = AlterUser { if_exists, users: vec![spec], default_role: None, options: UserOptions::default() };
            return Ok(StatementKind::AlterUser(Box::new(alter)));
        }
        let users = self.list(|p| p.user_spec(true))?;
        let mut alter = AlterUser { if_exists, users, default_role: None, options: UserOptions::default() };
        if alter.users.len() == 1 && self.eat_kws(&[Kw::DEFAULT, Kw::ROLE])? {
            alter.default_role = Some(self.role_choice(false)?);
        } else {
            alter.options = self.user_options()?;
        }
        Ok(StatementKind::AlterUser(Box::new(alter)))
    }

    fn user_spec(&mut self, alter: bool) -> Res<UserSpec> {
        let mut spec = UserSpec { account: self.account()?, auth: Vec::new(), discard_old: false };
        self.user_auth(&mut spec, alter)?;
        Ok(spec)
    }

    fn user_auth(&mut self, spec: &mut UserSpec, alter: bool) -> Res<()> {
        if alter && self.eat_kws(&[Kw::DISCARD, Kw::OLD, Kw::PASSWORD])? {
            spec.discard_old = true;
            return Ok(());
        }
        if self.at_kw(Kw::IDENTIFIED) {
            spec.auth.push(self.auth_option(alter)?);
            while spec.auth.len() < 3 && self.eat_kw(Kw::AND) {
                spec.auth.push(self.auth_option(alter)?);
            }
        }
        Ok(())
    }

    fn auth_option(&mut self, alter: bool) -> Res<AuthOption> {
        self.expect_kw(Kw::IDENTIFIED)?;
        let plugin = if self.eat_kw(Kw::WITH) { Some(self.ident_or_text()?.name) } else { None };
        let mut option = AuthOption { plugin, secret: None, replace: None, retain: false };
        if self.eat_kw(Kw::BY) {
            option.secret = Some(self.password()?);
            if alter && self.eat_kw(Kw::REPLACE) {
                option.replace = Some(self.string()?);
            }
        } else if option.plugin.is_none() {
            return Err(self.error());
        } else if self.eat_kw(Kw::AS) {
            option.secret = Some(AuthSecret::Hash(match self.literal()? {
                Literal::String { value, charset: None } | Literal::Hex { value, charset: None } => value.into(),
                _ => return Err(self.error()),
            }));
        }
        option.retain = alter && self.eat_kws(&[Kw::RETAIN, Kw::CURRENT, Kw::PASSWORD])?;
        Ok(option)
    }

    /// `'password'`, or `RANDOM PASSWORD`.
    fn password(&mut self) -> Res<AuthSecret> {
        if self.eat_kws(&[Kw::RANDOM, Kw::PASSWORD])? {
            return Ok(AuthSecret::Random);
        }
        self.string().map(AuthSecret::Password)
    }

    fn user_options(&mut self) -> Res<UserOptions> {
        let mut options = UserOptions::default();
        if self.eat_kw(Kw::REQUIRE) {
            options.require = Some(match self.eat_any(&[Kw::NONE, Kw::SSL, Kw::X509]) {
                Some(Kw::NONE) => TlsRequirement::None,
                Some(Kw::SSL) => TlsRequirement::Ssl,
                Some(_) => TlsRequirement::X509,
                None => {
                    let (mut cipher, mut issuer, mut subject) = (None, None, None);
                    loop {
                        let slot = match self.expect_any(&[Kw::CIPHER, Kw::ISSUER, Kw::SUBJECT])? {
                            Kw::CIPHER => &mut cipher,
                            Kw::ISSUER => &mut issuer,
                            _ => &mut subject,
                        };
                        if slot.is_some() {
                            return Err(self.error());
                        }
                        *slot = Some(self.string()?);
                        self.eat_kw(Kw::AND);
                        if !self.at_any(&[Kw::CIPHER, Kw::ISSUER, Kw::SUBJECT]) {
                            break;
                        }
                    }
                    TlsRequirement::Specific { cipher, issuer, subject }
                }
            });
        }
        if self.eat_kw(Kw::WITH) {
            let limits = [
                Kw::MAX_QUERIES_PER_HOUR, Kw::MAX_UPDATES_PER_HOUR, Kw::MAX_CONNECTIONS_PER_HOUR, Kw::MAX_USER_CONNECTIONS,
            ];
            let mut limit = Some(self.expect_any(&limits)?);
            while let Some(kw) = limit {
                let n = Some(self.number()?);
                match kw {
                    Kw::MAX_QUERIES_PER_HOUR => options.max_queries = n,
                    Kw::MAX_UPDATES_PER_HOUR => options.max_updates = n,
                    Kw::MAX_CONNECTIONS_PER_HOUR => options.max_connections = n,
                    _ => options.max_user_connections = n,
                }
                limit = self.eat_any(&limits);
            }
        }
        while let Some(kw) =
            self.eat_any(&[Kw::PASSWORD, Kw::FAILED_LOGIN_ATTEMPTS, Kw::PASSWORD_LOCK_TIME, Kw::ACCOUNT])
        {
            match kw {
                Kw::PASSWORD => self.password_option(&mut options)?,
                Kw::FAILED_LOGIN_ATTEMPTS => options.failed_login_attempts = Some(self.number()?),
                Kw::PASSWORD_LOCK_TIME => {
                    options.password_lock = Some(if self.eat_kw(Kw::UNBOUNDED) {
                        PasswordLock::Unbounded
                    } else {
                        PasswordLock::Days(self.number()?)
                    })
                }
                _ => options.locked = Some(self.expect_any(&[Kw::LOCK, Kw::UNLOCK])? == Kw::LOCK),
            }
        }
        if self.eat_kw(Kw::COMMENT) {
            options.comment = Some(self.string()?);
        } else if self.eat_kw(Kw::ATTRIBUTE) {
            options.attribute = Some(self.string()?);
        }
        Ok(options)
    }

    /// After PASSWORD among a user's options.
    fn password_option(&mut self, options: &mut UserOptions) -> Res<()> {
        let setting = |p: &mut Self| Ok(p.or_default(Self::number)?.map_or(Setting::Default, Setting::Value));
        match self.expect_any(&[Kw::EXPIRE, Kw::HISTORY, Kw::REUSE, Kw::REQUIRE])? {
            Kw::EXPIRE => {
                options.password_expire = Some(if self.eat_kw(Kw::DEFAULT) {
                    PasswordExpire::Default
                } else if self.eat_kw(Kw::NEVER) {
                    PasswordExpire::Never
                } else if self.eat_kw(Kw::INTERVAL) {
                    let days = self.number()?;
                    self.expect_kw(Kw::DAY)?;
                    PasswordExpire::Days(days)
                } else {
                    PasswordExpire::Now
                });
            }
            Kw::HISTORY => options.password_history = Some(setting(self)?),
            Kw::REUSE => {
                self.expect_kw(Kw::INTERVAL)?;
                let days = setting(self)?;
                if days != Setting::Default {
                    self.expect_kw(Kw::DAY)?;
                }
                options.password_reuse_days = Some(days);
            }
            _ => {
                self.expect_kw(Kw::CURRENT)?;
                options.password_require_current = Some(match self.eat_any(&[Kw::DEFAULT, Kw::OPTIONAL]) {
                    Some(Kw::DEFAULT) => Setting::Default,
                    Some(_) => Setting::Value(0),
                    None => Setting::Value(1),
                });
            }
        }
        Ok(())
    }

    /// `set_role`: SET ROLE takes DEFAULT and ALL EXCEPT too, as does ALTER USER's DEFAULT ROLE not.
    pub fn role_choice(&mut self, set_role: bool) -> Res<RoleChoice> {
        if self.eat_kw(Kw::NONE) {
            return Ok(RoleChoice::None);
        }
        if set_role && self.eat_kw(Kw::DEFAULT) {
            return Ok(RoleChoice::Default);
        }
        if self.eat_kw(Kw::ALL) {
            if set_role && self.eat_kw(Kw::EXCEPT) {
                return Ok(RoleChoice::AllExcept(self.list(Self::role)?));
            }
            return Ok(RoleChoice::All);
        }
        Ok(RoleChoice::Roles(self.list(Self::role)?))
    }

    /// After `SET PASSWORD`.
    pub fn set_password(&mut self) -> Res<StatementKind> {
        let user = if self.eat_kw(Kw::FOR) { Some(self.account()?) } else { None };
        let password = if self.eat_kws(&[Kw::TO, Kw::RANDOM])? {
            AuthSecret::Random
        } else {
            self.expect(Tok::Eq)?;
            AuthSecret::Password(self.string()?)
        };
        let replace = if self.eat_kw(Kw::REPLACE) { Some(self.string()?) } else { None };
        let retain = self.eat_kws(&[Kw::RETAIN, Kw::CURRENT, Kw::PASSWORD])?;
        Ok(StatementKind::SetPassword(Box::new(SetPassword { user, password, replace, retain })))
    }

    fn granted(&mut self) -> Res<Granted> {
        let start = self.tok.start;
        for (words, name) in PRIVILEGES {
            let there = self.at_kw(words[0])
                && words[1..].iter().enumerate().all(|(i, word)| self.peek(i + 1) == Tok::Kw(*word));
            if there {
                words.iter().for_each(|_| {
                    self.advance();
                });
                let columns = self.privilege_columns()?;
                return Ok(Granted::Privilege(Privilege { kind: PrivilegeKind::Static(name), columns }, start));
            }
        }
        let name = self.role()?;
        // `BACKUP_ADMIN` may not have columns, but the error for that is the engine's.
        if self.at(Tok::LParen) {
            return Ok(Granted::Privilege(self.dynamic(name)?, start));
        }
        Ok(Granted::Name(name))
    }

    fn privilege_columns(&mut self) -> Res<Vec<Ident>> {
        if self.at(Tok::LParen) { self.idents() } else { Ok(Vec::new()) }
    }

    fn dynamic(&mut self, name: Account) -> Res<Privilege> {
        let Account::Named { user, host: None, .. } = name else { return Err(self.error()) };
        let columns = self.privilege_columns()?;
        Ok(Privilege { kind: PrivilegeKind::Dynamic(user.to_ascii_uppercase()), columns })
    }

    /// What comes before ON, TO or FROM, once it is known to be privileges.
    fn privileges(&mut self, granted: Vec<Granted>) -> Res<Vec<Privilege>> {
        granted
            .into_iter()
            .map(|g| match g {
                Granted::Privilege(privilege, _) => Ok(privilege),
                Granted::Name(name) => self.dynamic(name),
            })
            .collect()
    }

    fn roles(&mut self, granted: Vec<Granted>) -> Res<Vec<Account>> {
        granted
            .into_iter()
            .map(|g| match g {
                Granted::Name(name) => Ok(name),
                Granted::Privilege(_, start) => {
                    Err(ParseError::near("Illegal authorization identifier", self.sql, start))
                }
            })
            .collect()
    }

    /// `ALL [PRIVILEGES]`, if it is there.
    fn all_privileges(&mut self) -> Option<Vec<Privilege>> {
        if !self.eat_kw(Kw::ALL) {
            return None;
        }
        self.eat_kw(Kw::PRIVILEGES);
        Some(vec![Privilege { kind: PrivilegeKind::All, columns: Vec::new() }])
    }

    /// After ON.
    fn privilege_level(&mut self) -> Res<PrivilegeLevel> {
        let routine = match self.tok.kind {
            // Each may be a table's name too.
            Tok::Kw(Kw::TABLE) => None,
            Tok::Kw(Kw::PROCEDURE) => Some(RoutineKind::Procedure),
            Tok::Kw(Kw::FUNCTION) => Some(RoutineKind::Function),
            _ => return self.privilege_object(),
        };
        self.advance();
        match (routine, self.privilege_object()?) {
            (None, level) => Ok(level),
            (Some(kind), PrivilegeLevel::Table(name)) => Ok(PrivilegeLevel::Routine(kind, name)),
            _ => Err(self.error()),
        }
    }

    fn privilege_object(&mut self) -> Res<PrivilegeLevel> {
        if self.eat(Tok::Star) {
            if !self.eat(Tok::Dot) {
                return Ok(PrivilegeLevel::CurrentDatabase);
            }
            self.expect(Tok::Star)?;
            return Ok(PrivilegeLevel::Global);
        }
        let first = self.ident()?;
        if self.at(Tok::Dot) && self.peek(1) == Tok::Star {
            self.advance();
            self.advance();
            return Ok(PrivilegeLevel::Database(first));
        }
        if self.at(Tok::Dot) {
            return Ok(PrivilegeLevel::Table(ObjectName { schema: Some(first), name: self.after_dot()? }));
        }
        Ok(PrivilegeLevel::Table(ObjectName { schema: None, name: first }))
    }

    pub fn grant(&mut self) -> Res<StatementKind> {
        self.advance();
        let grant_option = |p: &mut Self| p.eat_kws(&[Kw::WITH, Kw::GRANT, Kw::OPTION]);
        if self.at_kw(Kw::PROXY) && self.peek(1) == Tok::Kw(Kw::ON) {
            self.expect_kws(&[Kw::PROXY, Kw::ON])?;
            let on = self.account()?;
            self.expect_kw(Kw::TO)?;
            let to = self.list(Self::account)?;
            let with_grant_option = grant_option(self)?;
            return Ok(StatementKind::Grant(Box::new(Grant::Proxy { on, to, with_grant_option })));
        }
        let all = self.all_privileges();
        let granted = if all.is_some() { Vec::new() } else { self.list(Self::granted)? };
        if all.is_none() && self.at_kw(Kw::TO) {
            let roles = self.roles(granted)?;
            self.advance();
            let to = self.list(Self::account)?;
            let with_admin_option = self.eat_kws(&[Kw::WITH, Kw::ADMIN, Kw::OPTION])?;
            return Ok(StatementKind::Grant(Box::new(Grant::Roles { roles, to, with_admin_option })));
        }
        self.expect_kw(Kw::ON)?;
        let privileges = match all {
            Some(all) => all,
            None => self.privileges(granted)?,
        };
        let on = self.privilege_level()?;
        self.expect_kw(Kw::TO)?;
        let to = self.list(Self::account)?;
        let with_grant_option = grant_option(self)?;
        let mut as_user = None;
        if self.eat_kw(Kw::AS) {
            let user = self.account()?;
            let roles = if self.eat_kws(&[Kw::WITH, Kw::ROLE])? { Some(self.role_choice(true)?) } else { None };
            as_user = Some((user, roles));
        }
        Ok(StatementKind::Grant(Box::new(Grant::Privileges { privileges, on, to, with_grant_option, as_user })))
    }

    pub fn revoke(&mut self) -> Res<StatementKind> {
        self.advance();
        let if_exists = self.if_exists()?;
        let what = self.revoked()?;
        self.expect_kw(Kw::FROM)?;
        let from = self.list(Self::account)?;
        let ignore_unknown_user = self.eat_kws(&[Kw::IGNORE, Kw::UNKNOWN, Kw::USER])?;
        Ok(StatementKind::Revoke(Box::new(Revoke { if_exists, ignore_unknown_user, from, what })))
    }

    fn revoked(&mut self) -> Res<RevokeWhat> {
        if self.at_kw(Kw::PROXY) && self.peek(1) == Tok::Kw(Kw::ON) {
            self.expect_kws(&[Kw::PROXY, Kw::ON])?;
            return Ok(RevokeWhat::Proxy(self.account()?));
        }
        if let Some(privileges) = self.all_privileges() {
            if self.eat(Tok::Comma) {
                self.expect_kws(&[Kw::GRANT, Kw::OPTION])?;
                return Ok(RevokeWhat::Everything);
            }
            self.expect_kw(Kw::ON)?;
            return Ok(RevokeWhat::Privileges { privileges, on: self.privilege_level()? });
        }
        let granted = self.list(Self::granted)?;
        if self.eat_kw(Kw::ON) {
            let privileges = self.privileges(granted)?;
            return Ok(RevokeWhat::Privileges { privileges, on: self.privilege_level()? });
        }
        Ok(RevokeWhat::Roles(self.roles(granted)?))
    }
}
