//! What of a change's preview somebody reads who can't write to its repo, or who may be anybody
//! (a public repo's page, a comment on a public pull request).

use crate::Code;
use crate::model::{Change, Preview, RepoRow, WHY_IS_FOR_WRITERS};

impl Preview {
    /// As somebody sees it who can read the repo but not write to it: that it failed (its release's
    /// rehearsal too), never why, and in a public repo no value either ([`Preview::hide_values`]).
    pub(crate) fn hide_from_reader(&mut self, public: bool) {
        if self.error.is_some() {
            self.error = Some(self.error_for_readers());
        }
        if let Some(why) = self.environment.as_mut().and_then(|e| e.rehearsal.as_mut()).and_then(|r| r.error.as_mut()) {
            *why = WHY_IS_FOR_WRITERS.into();
        }
        if public {
            self.hide_values();
        }
    }

    /// Without what the app printed (an error's text holds whatever it was about: an address, a
    /// person's mail, a key), without the values in what its release did to the tables, and without
    /// which secret value it serves and where: whoever may be anybody would only have to open it.
    /// How many there are of each, and which tables and columns changed, stay. Nor with the name of
    /// the span that made a route slower: it's in the app's traces, on none of its pages. Nor which
    /// of its visitors' requests answer differently than main's: a path may name one of them.
    ///
    /// What its pages say (why a flow failed on them, their words, a finding's markup) stays while
    /// anybody can open the preview and read it there; else only that it's so, and how many.
    pub(crate) fn hide_values(&mut self) {
        let Some(e) = self.environment.as_mut() else { return };
        for line in e.schema_changes.iter_mut().flatten() {
            *line = schema_without_values(line);
        }
        for error in e.new_errors.iter_mut().flat_map(|n| &mut n.errors) {
            error.title.clear();
        }
        if let Some(h) = e.page_health.as_mut() {
            (h.first_error, h.first_failed) = (None, None);
        }
        for served in &mut e.served_secrets {
            (served.key, served.path) = (String::new(), String::new());
        }
        for route in e.slower_routes.iter_mut().flat_map(|s| &mut s.routes) {
            route.grew = None;
        }
        if let Some(r) = e.replay.as_mut() {
            r.differ.clear();
        }
        if e.open {
            return;
        }
        if let Some(words) = e.base_change.as_mut().and_then(|b| b.text.as_mut()) {
            (words.added, words.removed) = (Vec::new(), Vec::new());
        }
        for issue in e.page_a11y.iter_mut().flat_map(|a| &mut a.issues) {
            (issue.first, issue.help) = (None, None);
        }
        for step in e.pages.iter_mut().filter_map(|p| p.step.as_mut()) {
            step.clear();
        }
        let Some(v) = e.visual_review.as_mut() else { return };
        for said in v.pages.iter_mut().filter_map(|p| p.failed.as_mut()) {
            *said = at_step(said);
        }
        for f in &mut v.flows {
            f.why = None;
            f.retried = f.retried.as_deref().map(at_step);
        }
    }
}

/// Where a flow failed, of what it says ("step 4: click #pay: nothing matched"): "step 4".
pub(crate) fn at_step(said: &str) -> String {
    let step = said.strip_prefix("step ").map(|s| s.split(':').next().unwrap_or("")).filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    step.map_or("a step".into(), |n| format!("step {n}"))
}

/// `c` as the host its repo is on may show it, on a pull request, a status or a check: without the
/// values where who reads it there may be anybody.
pub(crate) fn on_host(r: &RepoRow, c: &Change) -> Change {
    let anybody = crate::github::readers_on_host(r) == crate::github::CommentReaders::Anybody;
    without_values(c, anybody)
}

/// `c` as roll's reviewer may read it: what it quotes is in a review that everybody who reads the
/// repo reads, here and on its host.
pub(crate) fn for_a_review(r: &RepoRow, c: &Change) -> Change {
    let hosted = r.github.is_some() || r.remote.is_some();
    let anybody = Code::is_public(r) || (hosted && crate::github::readers_on_host(r) == crate::github::CommentReaders::Anybody);
    without_values(c, anybody)
}

fn without_values(c: &Change, anybody: bool) -> Change {
    let mut c = c.clone();
    if anybody && let Some(p) = c.preview.as_mut() {
        p.hide_values();
    }
    c
}

/// A preview's change as its event stream sends it to a reader: `data` is the change, or
/// `{change, preview, teardown?}`.
pub(crate) fn hide_in_event(data: &mut serde_json::Value, public: bool) {
    for key in ["teardown", "preview_teardown"] {
        if let Some(said) = data.get_mut(key).filter(|said| said.is_string()) {
            *said = WHY_IS_FOR_WRITERS.into();
        }
    }
    if let Some(preview) = data.get_mut("preview").filter(|p| p.is_object()) {
        *preview = serde_json::from_value::<Preview>(preview.take())
            .map(|mut p| {
                p.hide_from_reader(public);
                serde_json::to_value(p).unwrap_or_default()
            })
            .unwrap_or_default();
    }
}

/// A line of roll previews' schema diff (`+ column public.users.plan text default 'free'`) with its
/// names, types and kind of change, and `…` for each value: a default, a check, an index's
/// condition, an enum's labels, any other literal.
fn schema_without_values(line: &str) -> String {
    let (sign, rest) = line.split_at(line.find(|c: char| !matches!(c, '+' | '-' | ' ')).unwrap_or(line.len()));
    let cut = |at: &str, end: &str| find_unquoted(rest, at).map(|i| format!("{sign}{}{at}{end}", &rest[..i]));
    let shown = match rest.split(' ').next().unwrap_or("") {
        "column" | "view" => cut(" default ", "…"),
        "constraint" => cut(" CHECK ", "(…)").or_else(|| cut(" WHERE ", "(…)")),
        "index" => cut(" WHERE ", "(…)"),
        "type" => cut(" enum ", "(…)"),
        _ => None,
    };
    // A search index's line is its name alone (`index logs-2026.12.24`): nothing in it is a value.
    let numbers = rest.starts_with("constraint ") || rest.starts_with("index CREATE ");
    without_literals(shown.as_deref().unwrap_or(line), numbers)
}

/// Where `what` starts in `s`, outside a quoted name and a literal.
fn find_unquoted(s: &str, what: &str) -> Option<usize> {
    let mut quote = None;
    for (i, c) in s.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if s[i..].starts_with(what) => return Some(i),
            None => {}
        }
    }
    None
}

/// `s` with `'…'` for each literal (one cut off too), and with `numbers` `…` for each number that
/// isn't part of a name. Quoted names stay.
fn without_literals(s: &str, numbers: bool) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    let mut before = ' ';
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                out.push(c);
                for c in chars.by_ref() {
                    out.push(c);
                    if c == '"' {
                        break;
                    }
                }
            }
            '\'' => {
                // A quote in it is written twice: what follows the first is still the literal.
                while let Some(c) = chars.next() {
                    if c == '\'' && chars.next_if_eq(&'\'').is_none() {
                        break;
                    }
                }
                out.push_str("'…'");
            }
            _ if numbers && c.is_ascii_digit() && !(before.is_alphanumeric() || matches!(before, '_' | '$')) => {
                while chars.next_if(|c| c.is_ascii_alphanumeric() || *c == '.').is_some() {}
                out.push('…');
            }
            _ => out.push(c),
        }
        before = c;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::schema_without_values;

    #[test]
    fn a_schema_change_keeps_its_names_and_loses_its_values() {
        for (line, shown) in [
            ("+ table public.users", "+ table public.users"),
            ("+ column public.users.plan character varying(20) not null default 'free'::character varying", "+ column public.users.plan character varying(20) not null default …"),
            ("- column public.users.\"the default '\" text", "- column public.users.\"the default '\" text"),
            ("+ constraint mail_ours on public.users CHECK ((mail ~~ '%@acme.com'::text))", "+ constraint mail_ours on public.users CHECK (…)"),
            ("+ constraint a_b_fkey on public.a FOREIGN KEY (b_id) REFERENCES b(id) ON DELETE SET DEFAULT", "+ constraint a_b_fkey on public.a FOREIGN KEY (b_id) REFERENCES b(id) ON DELETE SET DEFAULT"),
            ("+ index CREATE INDEX orders_2 ON public.orders USING btree (id) WHERE (customer = 'ada@acme.com'::text)", "+ index CREATE INDEX orders_2 ON public.orders USING btree (id) WHERE (…)"),
            ("+ index CREATE INDEX x ON public.orders USING btree (((data ->> 'it''s ada'::text)), ((tenant = 4711)))", "+ index CREATE INDEX x ON public.orders USING btree (((data ->> '…'::text)), ((tenant = …)))"),
            ("+ type public.tier enum ('free', 'acme-only')", "+ type public.tier enum (…)"),
            // Cut at the diff's longest line, in the middle of a literal.
            ("+ index CREATE INDEX x ON public.orders USING btree ((data ->> 'ada@ac…", "+ index CREATE INDEX x ON public.orders USING btree ((data ->> '…'"),
            ("+ index logs-2026.12.24", "+ index logs-2026.12.24"),
            ("… 12 more", "… 12 more"),
        ] {
            assert_eq!(schema_without_values(line), shown);
        }
    }
}
