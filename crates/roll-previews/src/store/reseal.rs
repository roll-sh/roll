//! Resealing under a rotated deployment key (docs/secrets.md, "Key rotation"; docs/previews.md,
//! "Credentials at rest"): everything roll previews keeps sealed that only another key opens (the
//! rotation's previous key) is sealed again with the current one. A finished pass reports this
//! pass's progress only: whether the previous key can go is docs/secrets.md's "Key rotation". Each
//! column's associated data is what its own code seals it to:
//!
//! - `settings.json`: the rules' pasted values (`env`, `env_for`), `replay_login`'s body and
//!   `checks.login`'s and `checks.logins`' steps, each sealed on its own inside the rules
//!   ([`Store::rules_values`]); a project's rules are one value here, counted once;
//! - `previews.vars`: a preview's own variables;
//! - `keys.value` (`screenshots`): the screenshot links' key;
//! - `resources.kept`, `pinned_data.kept`, `restore_points.kept`: what a branch's product handed
//!   out once (its credentials), live, at an earlier push and at a restore point;
//! - `replay_writes.sealed`: the writes a replay sends again;
//! - `note_recordings.sealed`, `note_drafts.sealed`: a note's recording, and a draft waiting;
//! - `sessions.sealed`, `sessions.log`: a kept session's recording, and its summary;
//! - `replay_assets.sealed`, `replay_asset_keys.sealed`: a replay's pictures and fonts, and the
//!   key their digests are made with;
//! - `flows.steps`: a flow's typed values, each sealed on its own inside the steps.
//!
//! The pass is roll-keyring's ([`roll_keyring::reseal`]: pages of 250 rows and at most
//! [`PAGE_BYTES`] of sealed values (a recording is up to 2 MiB, a replay's picture over 1 MB), one write each, each value
//! replaced only while it's still the one read, a cursor per current key in `reseal_cursors`). Only
//! a node that seals with the rotation's new key reseals, and of those only previews' leader (the
//! cluster singleton `previews`), a few pages a minute (`Engine::run`).

use super::*;
use crate::ports::Sealer;
use roll_keyring::reseal::{Column, Heartbeat, Status, Sweep};
use roll_keyring::{Reseal, Resealer};

/// What [`Store::resealed`] says of the current key.
pub type Resealed = Status;

/// How a column holds what's sealed.
#[derive(Clone, Copy)]
enum Which {
    /// The whole value.
    Whole,
    /// A project's rules: values inside the JSON, each bound to its project, scope and name.
    Rules,
    /// A flow's steps: each typed value inside the JSON, bound to its flow, step and field.
    Flow,
}

/// Sealed values a reseal page reads at most (past its first row): its write stays small whatever
/// a column's rows hold.
const PAGE_BYTES: i64 = 8 << 20;

/// Each whole value only where it's sealed (`v1:…`): one may be empty, or kept in the clear from
/// before the node had a key.
const COLUMNS: &[Column<Which>] = &[
    Column::new("settings", &["project_id"], "json", Which::Rules, |v| v[0].clone()).only("json LIKE '%v1:%'").bytes(PAGE_BYTES),
    Column::new("previews", &["id"], "vars", Which::Whole, |v| vars_aad(&v[0])).only("vars LIKE 'v1:%'").bytes(PAGE_BYTES),
    Column::new("keys", &["name"], "value", Which::Whole, |_| SIGNING_AAD.to_string()).only("name = 'screenshots' AND value LIKE 'v1:%'").bytes(PAGE_BYTES),
    Column::new("resources", &["preview_id", "kind", "parent"], "kept", Which::Whole, |v| kept_of(&v[0], &v[1], &v[2], "")).only("kept LIKE 'v1:%'").bytes(PAGE_BYTES),
    Column::new("pinned_data", &["preview_id", "revision", "kind", "parent"], "kept", Which::Whole, |v| kept_of(&v[0], &v[2], &v[3], &v[1])).only("kept LIKE 'v1:%'").bytes(PAGE_BYTES),
    Column::new("restore_points", &["preview_id", "point", "kind", "parent"], "kept", Which::Whole, |v| kept_of(&v[0], &v[2], &v[3], &v[1])).only("kept LIKE 'v1:%'").bytes(PAGE_BYTES),
    Column::new("replay_writes", &["id"], "sealed", Which::Whole, |v| write_aad(&v[1], &v[0])).more(&["preview_id"]).only("sealed LIKE 'v1:%'").bytes(PAGE_BYTES),
    Column::new("note_recordings", &["preview_id", "token"], "sealed", Which::Whole, |v| recording_aad(&v[0], &v[1])).only("sealed LIKE 'v1:%'").bytes(PAGE_BYTES),
    Column::new("note_drafts", &["preview_id", "token"], "sealed", Which::Whole, |v| draft_aad(&v[0], &v[1])).only("sealed LIKE 'v1:%'").bytes(PAGE_BYTES),
    Column::new("sessions", &["preview_id", "id"], "sealed", Which::Whole, |v| session_aad(&v[0], &v[1])).only("sealed LIKE 'v1:%'").bytes(PAGE_BYTES),
    Column::new("sessions", &["preview_id", "id"], "log", Which::Whole, |v| session_log_aad(&v[0], &v[1])).only("log LIKE 'v1:%'").bytes(PAGE_BYTES),
    Column::new("replay_assets", &["preview_id", "digest"], "sealed", Which::Whole, |v| replay_asset_aad(&v[0], &v[1])).only("sealed LIKE 'v1:%'").bytes(PAGE_BYTES),
    Column::new("replay_asset_keys", &["preview_id"], "sealed", Which::Whole, |v| replay_asset_key_aad(&v[0])).only("sealed LIKE 'v1:%'").bytes(PAGE_BYTES),
    Column::new("flows", &["id"], "steps", Which::Flow, |v| flow_aad(&v[1], &v[0])).more(&["project_id"]).bytes(PAGE_BYTES),
];

/// A branch's credentials' associated data from its row; a kind no version wrote opens nothing.
fn kept_of(id: &str, kind: &str, parent: &str, of: &str) -> String {
    Kind::parse(kind).map(|k| kept_aad(id, k, parent, of)).unwrap_or_default()
}

/// The sealer's own reseal, and the values inside a project's rules and a flow's steps.
struct Keys<'a>(&'a dyn Resealer<Which = ()>);

/// What a reseal of the values inside one JSON did.
#[derive(Default)]
struct Inside {
    moved: bool,
    unopened: bool,
}

impl Inside {
    /// `sealed`, sealed to `aad`, moved onto the current key where it opens with another.
    fn one(&mut self, keys: &Keys<'_>, aad: &str, sealed: &mut String) {
        match keys.0.reseal((), aad, sealed) {
            Reseal::Current => {}
            Reseal::Unopened => self.unopened = true,
            Reseal::New(new) => (*sealed, self.moved) = (new, true),
        }
    }

    /// A JSON string sealed to `aad`, if it's one.
    fn value(&mut self, keys: &Keys<'_>, aad: &str, v: Option<&mut serde_json::Value>) {
        if let Some(v) = v
            && let Some(s) = v.as_str().filter(|s| s.starts_with("v1:"))
        {
            let mut s = s.to_string();
            self.one(keys, aad, &mut s);
            *v = serde_json::Value::String(s);
        }
    }

    /// What the whole value becomes: left as it is when anything in it opens with no key here
    /// (it fails to read as a whole already).
    fn done(self, json: impl FnOnce() -> String) -> Reseal {
        match self {
            Inside { unopened: true, .. } => Reseal::Unopened,
            Inside { moved: true, .. } => Reseal::New(json()),
            _ => Reseal::Current,
        }
    }
}

impl Keys<'_> {
    /// A project's rules, as [`Store::rules_values`] seals them.
    fn rules(&self, project: &str, json: &str) -> Reseal {
        use crate::settings::{GITHUB_LOGIN_SCOPE, REPLAY_LOGIN_SCOPE, logins_scope};
        let Ok(mut rules) = serde_json::from_str::<serde_json::Value>(json) else { return Reseal::Current };
        // An older node's rules (the check rules under `github`) are read as today's.
        crate::settings::upgrade(&mut rules);
        let mut inside = Inside::default();
        if let Some(env) = rules.get_mut("env").and_then(|e| e.as_object_mut()) {
            for (name, v) in env.iter_mut() {
                inside.value(self, &rules_aad(project, "env", name), Some(v));
            }
        }
        if let Some(env_for) = rules.get_mut("env_for").and_then(|e| e.as_object_mut()) {
            for (pattern, vars) in env_for.iter_mut() {
                for (name, v) in vars.as_object_mut().into_iter().flatten() {
                    inside.value(self, &rules_aad(project, &format!("env_for {pattern}"), name), Some(v));
                }
            }
        }
        inside.value(self, &rules_aad(project, REPLAY_LOGIN_SCOPE, "body"), rules.pointer_mut("/replay_login/body"));
        inside.value(self, &rules_aad(project, GITHUB_LOGIN_SCOPE, "steps"), rules.pointer_mut("/checks/login/steps"));
        if let Some(logins) = rules.pointer_mut("/checks/logins").and_then(|l| l.as_object_mut()) {
            for (service, login) in logins.iter_mut() {
                inside.value(self, &rules_aad(project, &logins_scope(service), "steps"), login.get_mut("steps"));
            }
        }
        inside.done(|| rules.to_string())
    }

    /// A flow's steps, as [`Store::seal_flow_values`] seals them (`flow`: [`flow_aad`]).
    fn flow(&self, flow: &str, json: &str) -> Reseal {
        use crate::flows::FlowStep;
        let Ok(mut steps) = serde_json::from_str::<Vec<FlowStep>>(json) else { return Reseal::Current };
        let mut inside = Inside::default();
        for (i, step) in steps.iter_mut().enumerate() {
            if let FlowStep::Type(sel, Some(v)) = step
                && let Some(sealed) = v.strip_prefix(SEALED_VALUE)
            {
                let mut sealed = sealed.to_string();
                inside.one(self, &flow_step_aad(flow, i, sel), &mut sealed);
                *v = format!("{SEALED_VALUE}{sealed}");
            }
        }
        inside.done(|| serde_json::to_string(&steps).expect("JSON"))
    }
}

impl Resealer for Keys<'_> {
    type Which = Which;

    fn key_id(&self) -> String {
        self.0.key_id()
    }

    fn opening_ids(&self) -> Vec<String> {
        self.0.opening_ids()
    }

    fn rotating(&self) -> bool {
        self.0.rotating()
    }

    fn reseal(&self, which: Which, aad: &str, sealed: &str) -> Reseal {
        match which {
            Which::Whole => self.0.reseal((), aad, sealed),
            Which::Rules => self.rules(aad, sealed),
            Which::Flow => self.flow(aad, sealed),
        }
    }
}

/// rolld's sealer: AES-256-GCM under the deployment key's ring, as roll's reviewer keys are
/// (`code_review::secret`), so the reseal moves it.
impl Sealer for code_review::secret::Sealer {
    fn seal(&self, aad: &str, plain: &str) -> String {
        code_review::secret::Sealer::seal(self, aad, plain)
    }

    fn open(&self, aad: &str, sealed: &str) -> Option<String> {
        code_review::secret::Sealer::open(self, aad, sealed).ok()
    }

    fn seal_bytes(&self, aad: &str, plain: &[u8]) -> String {
        code_review::secret::Sealer::seal_bytes(self, aad, plain)
    }

    fn open_bytes(&self, aad: &str, sealed: &str) -> Option<Vec<u8>> {
        code_review::secret::Sealer::open_bytes(self, aad, sealed).ok()
    }

    fn resealer(&self) -> Option<&dyn Resealer<Which = ()>> {
        Some(self)
    }
}

/// The sweep's cursors and heartbeats: their table and key prefix.
const TABLE: &str = "reseal_cursors";
const PREFIX: &str = "previews:reseal";

fn sweep<'a>(keys: &'a Keys<'a>) -> Sweep<'a, Keys<'a>> {
    Sweep { sealer: keys, columns: COLUMNS, table: TABLE, prefix: PREFIX }
}

impl Store {
    fn resealer(&self) -> Option<&dyn Resealer<Which = ()>> {
        self.sealer.get().and_then(|s| s.resealer())
    }

    /// This node's heartbeat, which says which key it seals with: started with the sealer, on
    /// every node, rotating or not (roll-keyring's "Nodes still on the old key"); the sweep pages
    /// only while one runs.
    pub(crate) fn start_reseal_heartbeat(&self) {
        if let Some(r) = self.resealer() {
            let _ = self.reseal_heartbeat.set(Heartbeat::start(self.db.clone(), TABLE, PREFIX, &Keys(r)));
        }
    }

    /// Tests: every node's heartbeat as if it stopped a window ago.
    #[doc(hidden)]
    pub fn backdate_reseal_heartbeats(&self) -> Result<()> {
        let now = self.db.now_ms()?;
        Ok(self.db.write(|c| roll_keyring::reseal::backdate_heartbeats(c, TABLE, PREFIX, now))?)
    }

    /// The reseal under the current deployment key; none without one.
    pub fn resealed(&self) -> Result<Option<Resealed>> {
        let Some(keys) = self.resealer().map(Keys) else { return Ok(None) };
        let now = self.db.now_ms()?;
        Ok(Some(self.db.read(|c| sweep(&keys).status_at(c, now))?))
    }

    /// One page of the reseal: `false` once a pass under the current key is finished (or none is
    /// needed). Each page is one write.
    pub fn reseal_page(&self) -> Result<bool> {
        let Some(keys) = self.resealer().filter(|r| r.rotating()).map(Keys) else { return Ok(false) };
        let now = self.db.now_ms()?;
        Ok(self.db.write(|c| sweep(&keys).page(c, now))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use roll_keyring::DeploymentKeys;

    const OLD: &str = "fake-old-deployment-key-0123456789abcdef";
    const NEW: &str = "fake-new-deployment-key-0123456789abcdef";

    fn keyed(file: &std::path::Path, keys: DeploymentKeys) -> Store {
        let s = Store::open(&Target::Sqlite(file.to_path_buf()), Default::default()).unwrap();
        s.set_sealer(std::sync::Arc::new(code_review::secret::Sealer::with_keys(&keys).unwrap())).unwrap();
        s
    }

    /// Sealing what's in the clear at start writes back only what's still as it read it: the
    /// reseal sweep (or an edit) rewriting a project's rules between that read and the write
    /// keeps its value, never the start's older copy.
    #[test]
    fn sealing_at_start_never_overwrites_rules_rewritten_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&Target::Sqlite(dir.path().join("p.db")), Default::default()).unwrap();
        // Rules an older roll kept in the clear (a store with no sealer refuses pasted values now).
        let mut rules: serde_json::Value = serde_json::to_value(Settings::default()).unwrap();
        rules["env"] = serde_json::json!({ "TOKEN": "tok_clear_42" });
        let clear = rules.to_string();
        s.db.write(|c| c.execute("INSERT INTO settings (project_id, json, updated_at) VALUES ('prj_1', ?, 0)", [clear.as_str()])).unwrap();
        let _ = s.sealer.set(std::sync::Arc::new(code_review::secret::Sealer::with_keys(&DeploymentKeys::from(NEW)).unwrap()));
        let meanwhile = r#"{"written":"meanwhile"}"#;
        s.seal_what_is_clear(|| {
            s.db.write(|c| c.execute("UPDATE settings SET json = ? WHERE project_id = 'prj_1'", [meanwhile])).unwrap();
        })
        .unwrap();
        let json: String = s.db.read(|c| c.query_row("SELECT json FROM settings WHERE project_id = 'prj_1'", (), |r| r.get(0))).unwrap();
        assert_eq!(json, meanwhile, "the rules written meanwhile stay");
    }

    /// After a rotation, the reseal seals again with the new key what only the previous one
    /// opened: a preview's variables, the rules' pasted values and sign-in body, and a flow's
    /// typed value read back as written through it, and then with the new key alone.
    #[test]
    fn a_rotation_reseals_what_only_the_previous_key_opens() {
        use crate::flows::{FlowFrom, FlowStep};
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("p.db");
        let before = keyed(&file, DeploymentKeys::from(OLD));
        let new = New {
            project_id: "prj_1".into(),
            key: "pr7".into(),
            project_name: "shop".into(),
            repo: "acme/web".into(),
            change_id: Some("chg_1".into()),
            branch: Some("feat".into()),
            number: Some(7),
            title: "t".into(),
            github_pr: Some(7),
            head: "cs_1".into(),
            trusted: true,
            state: State::Creating,
            expires_at: None,
            created_by: "roll".into(),
        };
        let (p, _) = before.create(&new).unwrap();
        before
            .update_vars(&p.id, |v| {
                v.insert("STRIPE_KEY".into(), "sk_test_51Hx9".into());
                Ok(())
            })
            .unwrap();
        let mut rules: serde_json::Value = serde_json::to_value(Settings::default()).unwrap();
        rules["env"] = serde_json::json!({ "TOKEN": "tok_rules_77" });
        rules["replay_login"] = serde_json::json!({ "path": "/login", "body": { "password": "pw_login_88" } });
        before.put_settings("prj_1", &serde_json::from_value(rules).unwrap()).unwrap();
        let from = FlowFrom { preview: p.id.clone(), repo: None, service: None, session: None, note: None, spec: None };
        let flow = before.create_flow("prj_1", "checkout", "/", &[FlowStep::Type("#card".into(), Some("4242 4242".into()))], &from, "ada").unwrap();
        let reads = |s: &Store| {
            assert_eq!(s.vars(&p.id).unwrap()["STRIPE_KEY"], "sk_test_51Hx9");
            let rules = s.settings("prj_1").unwrap();
            assert_eq!(rules.env["TOKEN"], "tok_rules_77");
            let body = rules.replay_login.unwrap().body_with(|_| None, |_| None).unwrap().0;
            assert_eq!(serde_json::from_slice::<serde_json::Value>(&body).unwrap(), serde_json::json!({ "password": "pw_login_88" }));
            assert_eq!(s.flow("prj_1", &flow.id).unwrap().unwrap().steps, [FlowStep::Type("#card".into(), Some("4242 4242".into()))]);
        };
        reads(&before);
        drop(before);

        // Rotated: the new key seals, the old one still opens; nothing is resealed yet.
        let rotated = keyed(&file, DeploymentKeys::new(NEW.to_string().into(), Some(OLD.to_string().into()), None).unwrap());
        // The node on the old key (the store before, dropped) stopped a while ago.
        rotated.backdate_reseal_heartbeats().unwrap();
        let status = rotated.resealed().unwrap().unwrap();
        assert!(!status.all && status.resealed == 0, "{status:?}");
        while rotated.reseal_page().unwrap() {}
        let status = rotated.resealed().unwrap().unwrap();
        assert_eq!((status.all, status.resealed, status.unopened), (false, 3, 0), "the variables, the rules and the flow; a pass that moves none confirms");
        while rotated.reseal_page().unwrap() {}
        let status = rotated.resealed().unwrap().unwrap();
        assert_eq!((status.all, status.resealed, status.unopened), (true, 3, 0));
        reads(&rotated);
        drop(rotated);

        // With the new key alone, everything opens.
        reads(&keyed(&file, DeploymentKeys::from(NEW)));
    }

    /// Rules an older roll kept with the check rules under `github` (a sealed `github.login`, a
    /// service's `github.logins`) are in today's shape after the next start, and their sign-ins
    /// still open: what's sealed moves as it is, under the associated data it was sealed with.
    #[test]
    fn sealed_sign_ins_stored_under_github_open_after_the_move() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("p.db");
        let sealer = code_review::secret::Sealer::with_keys(&DeploymentKeys::from(NEW)).unwrap();
        let steps = |typed: &str| serde_json::json!([{ "type": ["#pw", typed] }]).to_string();
        let mut rules = serde_json::to_value(Settings::default()).unwrap();
        rules.as_object_mut().unwrap().remove("checks");
        rules["github"]["screenshot"] = true.into();
        rules["github"]["login"] = serde_json::json!({ "page": "/login", "steps": sealer.seal(&rules_aad("prj_1", "github.login", "steps"), &steps("pw-first")) });
        rules["github"]["logins"] = serde_json::json!({ "admin": { "page": "/admin", "steps": sealer.seal(&rules_aad("prj_1", "github.logins.admin", "steps"), &steps("pw-admin")) } });
        let before = Store::open(&Target::Sqlite(file.clone()), Default::default()).unwrap();
        before.db.write(|c| c.execute("INSERT INTO settings (project_id, json, updated_at) VALUES ('prj_1', ?, 0)", [rules.to_string().as_str()])).unwrap();
        drop(before);
        let s = keyed(&file, DeploymentKeys::from(NEW));
        let stored: serde_json::Value = serde_json::from_str(&s.db.read(|c| c.query_row("SELECT json FROM settings WHERE project_id = 'prj_1'", (), |r| r.get::<_, String>(0))).unwrap()).unwrap();
        assert!(stored["github"].get("login").is_none() && stored["checks"]["login"]["steps"].as_str().is_some_and(|v| v.starts_with("v1:")), "moved, still sealed: {stored}");
        let read = s.settings("prj_1").unwrap();
        assert!(read.checks.screenshot);
        assert_eq!(read.checks.login.unwrap().steps.literals(), ["pw-first"]);
        assert_eq!(read.checks.logins["admin"].steps.literals(), ["pw-admin"]);
    }

    /// A reseal page reads at most [`PAGE_BYTES`] of sealed values: big recordings go a few a
    /// page, so one write never holds hundreds of MB.
    #[test]
    fn a_reseal_page_stops_at_its_byte_budget() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("p.db");
        let old = code_review::secret::Sealer::with_keys(&DeploymentKeys::from(OLD)).unwrap();
        // Seven recordings of about 1.6 MB sealed each: five fit in 8 MiB.
        let plain = "r".repeat(1_200_000);
        let before = keyed(&file, DeploymentKeys::from(OLD));
        for i in 0..7 {
            let token = format!("rrc_{i}");
            let sealed = old.seal(&recording_aad("prv_1", &token), &plain);
            before
                .db
                .write(|c| c.execute("INSERT INTO note_recordings (preview_id, token, owner, visitor, service, size, sealed, at, note_id) VALUES ('prv_1', ?, 'team', '', 'web', 1, ?, 1, 'n')", params![token, sealed]))
                .unwrap();
        }
        drop(before);
        let rotated = keyed(&file, DeploymentKeys::new(NEW.to_string().into(), Some(OLD.to_string().into()), None).unwrap());
        rotated.backdate_reseal_heartbeats().unwrap();
        let (mut done, mut most) = (0, 0);
        while rotated.reseal_page().unwrap() {
            let now = rotated.resealed().unwrap().unwrap().resealed;
            most = most.max(now - done);
            done = now;
        }
        assert_eq!((done, most), (7, 5), "every recording, at most five a page");
    }
}
