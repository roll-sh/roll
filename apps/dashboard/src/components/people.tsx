import { copyOrSay } from "@/lib/notice";
import { Copy, UserPlus } from "lucide-react";
import { useCallback, useEffect, useState, type ReactNode } from "react";
import { accountsApi, atDomains, testers, useSession, type BetaRequest, type DomainPolicy, type Invite, type Tester, type User } from "@/lib/accounts-api";
import { useOperatorToken } from "@/lib/code-token";
import { AppShell } from "./app-shell";
import { Link } from "./link";
import { LoadFailed } from "./loading";
import { PersonCredentials } from "./person-credentials";
import { SignInAsYourself } from "./sign-in-yourself";
import { Connecting, EmptyPanel } from "./ui";
import { copyPlain } from "@/lib/clipboard";
import { onlyMine } from "@/lib/only-mine";
import { toDo } from "@/lib/reauth";
import { confirmAction } from "@/components/confirm-dialog";

const card = "rounded-xl border border-line-2 bg-sheet inset-shadow-highlight";
const btn = "flex h-7 items-center gap-1.5 rounded-md border border-line-2 bg-raised px-2.5 text-[12px] font-medium inset-shadow-highlight transition-colors hover:border-line-3 disabled:opacity-50";
const primary = "h-8 rounded-lg bg-fg px-3.5 text-[12.5px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40";
const field = "h-8 rounded-lg border border-line-2 bg-canvas px-2.5 text-[12.5px] outline-none transition-colors focus:border-accent/60";
const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));
const when = (ms: number) => new Date(ms).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });

function Section({ title, lead, children }: { title: string; lead?: ReactNode; children: ReactNode }) {
  return (
    <section className="rise">
      <h2 className="text-[15px] font-semibold tracking-[-0.03em]">{title}</h2>
      {lead && <p className="mt-0.5 text-[12.5px] text-muted">{lead}</p>}
      <div className="mt-3">{children}</div>
    </section>
  );
}

/** "roll.sh, @roll.dev" as domains (the API checks them). */
const parseDomains = (text: string) => [...new Set(text.split(/[\s,]+/).map((d) => d.trim().toLowerCase().replace(/^@/, "")).filter(Boolean))];

/** `/dashboard/people` (admins, or the operator's token): whose addresses sign in, the people
 *  added, and everyone with an account. The operator's token invites the first person here, and
 *  (`yourself`, from "Sign in as yourself") becomes the person who holds its owner. */
export function PeoplePage({ yourself = false }: { yourself?: boolean }) {
  const session = useSession();
  const operator = useOperatorToken();
  const [users, setUsers] = useState<User[] | null>(null);
  const [invites, setInvites] = useState<Invite[]>([]);
  const [policy, setPolicy] = useState<DomainPolicy | null>(null);
  const [asked, setAsked] = useState<BetaRequest[]>([]);
  const [failed, setFailed] = useState<string | null>(null);
  const admin = (session.status === "signed_in" && session.user.admin) || operator;
  const load = useCallback(
    () =>
      Promise.all([accountsApi.users(), accountsApi.invites(), accountsApi.domainPolicy(), accountsApi.betaRequests()]).then(
        ([u, i, p, b]) => {
          setFailed(null);
          setUsers(u);
          setInvites(i);
          setPolicy(p);
          setAsked(b);
        },
        (e: unknown) => setFailed(errorText(e)),
      ),
    [],
  );
  useEffect(() => {
    if (admin) void load();
  }, [admin, load]);

  return (
    <AppShell crumb="People">
      <div className="mx-auto max-w-3xl">
        {(session.status === "loading" && !operator) || (admin && !users && !failed) ? (
          <Connecting shape="rows" rows={4} />
        ) : !admin ? (
          <EmptyPanel>
            <h2 className="text-[15px] font-medium">People</h2>
            <p className="max-w-md text-[13px] leading-relaxed text-muted">Who can sign in to roll, and the people added, are its admins&apos; to manage. Sign in as an admin, or with the admin token, to see them.</p>
          </EmptyPanel>
        ) : !users || !policy ? (
          <LoadFailed what="People" error={failed ?? ""} onRetry={() => void load()} />
        ) : (
          <div className="space-y-10">
            {yourself && operator && session.status !== "signed_in" && <SignInAsYourself users={users} />}
            <WhoCanSignIn policy={policy} users={users} mine={session.status === "signed_in" ? session.user.email : ""} onSaved={setPolicy} />
            {(policy.beta || asked.length > 0) && <BetaList asked={asked} on={Boolean(policy.beta)} reload={load} />}
            <PeopleList users={users} invites={invites} policy={policy} me={session.status === "signed_in" ? session.user.id : ""} reload={load} />
          </div>
        )}
      </div>
    </AppShell>
  );
}

export function WhoCanSignIn({ policy, users, mine, onSaved }: { policy: DomainPolicy; users: User[]; mine: string; onSaved: (p: DomainPolicy) => void }) {
  // Nothing saved yet: the admin's own domain, open to everyone there, is offered (one press of
  // Save); nothing holds until it's saved.
  const suggested = policy.domains.length === 0 && mine.includes("@");
  const [text, setText] = useState(suggested ? mine.slice(mine.lastIndexOf("@") + 1) : policy.domains.join(", "));
  const [open, setOpen] = useState(suggested || policy.open);
  const [beta, setBeta] = useState(Boolean(policy.beta));
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  /** What was there before the save, and after it: for Undo. */
  const [saved, setSaved] = useState<{ was: DomainPolicy; is: DomainPolicy } | null>(null);
  const domains = parseDomains(text);
  const changed = domains.join(",") !== policy.domains.join(",") || (open && domains.length > 0) !== policy.open || beta !== Boolean(policy.beta);
  // Accounts the list as typed would stop: said before saving, not found out after.
  const stops = domains.length === 0 || beta ? [] : users.filter((u) => !u.disabled && !domains.includes(u.email.slice(u.email.lastIndexOf("@") + 1)));
  // And the ones the beta would start again: the list alone was stopping them.
  const starts = policy.beta || !beta || policy.domains.length === 0 ? [] : users.filter((u) => !u.disabled && !policy.domains.includes(u.email.slice(u.email.lastIndexOf("@") + 1)));
  /** The policy is saved whole, so it's read right before: only what I changed goes on top of what others did since. */
  const put = async (was: DomainPolicy, mine: DomainPolicy) => {
    setError(null);
    setSaving(true);
    try {
      const now = await accountsApi.domainPolicy();
      const list = onlyMine(was.domains, mine.domains, now.domains);
      const opens = mine.open === was.open ? now.open : mine.open;
      const asks = Boolean(mine.beta) === Boolean(was.beta) ? Boolean(now.beta) : Boolean(mine.beta);
      const is = await accountsApi.setDomainPolicy({ domains: list, open: opens && list.length > 0, beta: asks });
      setText(is.domains.join(", "));
      setOpen(is.open);
      setBeta(Boolean(is.beta));
      onSaved(is);
      return { was: now, is };
    } catch (err) {
      setError(errorText(err));
      return null;
    } finally {
      setSaving(false);
    }
  };
  const choice = "flex cursor-pointer items-start gap-2.5 px-4 py-3 text-[12.5px]";
  return (
    <Section title="Who can sign in" lead="Whose email addresses can have an account. A change holds at once, for sessions and tokens alike.">
      <form
        className={card}
        onSubmit={async (e) => {
          e.preventDefault();
          setSaved(await put(policy, { domains, open: open && domains.length > 0, beta }));
        }}
      >
        <div className="flex flex-wrap items-center gap-3 px-4 py-3">
          <label htmlFor="domains" className="text-[12.5px] font-medium">
            Email domains
          </label>
          <input id="domains" value={text} onChange={(e) => setText(e.target.value)} placeholder="roll.sh" spellCheck={false} autoCapitalize="none" className={`${field} min-w-48 flex-1 font-mono`} />
        </div>
        <p className="border-t border-line px-4 py-2.5 text-[12px] text-muted [overflow-wrap:anywhere]">
          {beta ? (domains.length === 0 ? "Any address can sign in once an admin has added it or let it in." : `${atDomains(domains)} addresses, and anyone an admin has added or let in.`) : domains.length === 0 ? "No domain listed: any address an admin adds can sign in." : `Only ${atDomains(domains)} addresses can sign in. Everyone else is turned away, whoever added them.`}
          {policy.domains.length === 0 && changed && <span className="text-subtle"> Suggested from your own address: nothing holds until you save.</span>}
        </p>
        <label className={`${choice} border-t border-line`}>
          <input type="radio" name="join" className="mt-0.5" checked={!open || domains.length === 0} onChange={() => setOpen(false)} />
          <span>
            <span className="block font-medium">Only people added below</span>
            <span className="block text-muted">An admin adds each person by their address first.</span>
          </span>
        </label>
        <label className={`${choice} border-t border-line ${domains.length === 0 ? "opacity-50" : ""}`}>
          <input type="radio" name="join" className="mt-0.5" disabled={domains.length === 0} checked={open && domains.length > 0} onChange={() => setOpen(true)} />
          <span className="min-w-0 [overflow-wrap:anywhere]">
            <span className="block font-medium">Anyone with {domains.length === 0 ? "one of these addresses" : `a ${atDomains(domains)} address`}</span>
            <span className="block text-muted">Their first sign-in makes their account: a link sent to their address, or Google for a Workspace domain. Never as an admin.</span>
          </span>
        </label>
        <label className={`${choice} border-t border-line`}>
          <input type="checkbox" className="mt-0.5" checked={beta} onChange={(e) => setBeta(e.target.checked)} />
          <span>
            <span className="block font-medium">Beta: anyone else can ask to join</span>
            <span className="block text-muted">Someone new who signs in goes on a list. You let them in below, and they&apos;re emailed.</span>
          </span>
        </label>
        <div className="flex flex-wrap items-center gap-3 border-t border-line px-4 py-3">
          <button type="submit" disabled={!changed || saving} className={primary}>
            {saving ? "Saving…" : "Save"}
          </button>
          {changed && stops.length > 0 && (
            <span className="text-[12px] text-danger">
              Stops {stops.length === 1 ? `${stops[0].email}'s account` : `${stops.length} accounts at other addresses`} until the list takes {stops.length === 1 ? "its domain" : "their domains"} again.
            </span>
          )}
          {starts.length > 0 && (
            <span className="text-[12px] text-muted">
              {starts.length === 1 ? `${starts[0].email}'s account works` : `${starts.length} accounts at other addresses work`} again: the domains stop nobody while the beta is on.
            </span>
          )}
          {error && (
            <span role="alert" className="arrive text-[12px] text-danger">
              {error}
            </span>
          )}
          {saved && !changed && !error && (
            <span className="arrive flex items-center gap-2 text-[12px] text-muted">
              Saved. It holds from now.
              <button type="button" disabled={saving} className="font-medium text-accent hover:underline" onClick={async () => (await put(saved.is, saved.was)) && setSaved(null)}>
                Undo
              </button>
            </span>
          )}
        </div>
      </form>
    </Section>
  );
}

const VIA: Record<BetaRequest["via"], string> = { email: "by email", github: "with GitHub", google: "with Google" };
const ASKED: Record<BetaRequest["state"], { label: string; tone: string }> = {
  waiting: { label: "Waiting", tone: "text-accent" },
  approved: { label: "Let in, hasn't signed in yet", tone: "text-muted" },
  declined: { label: "Declined", tone: "text-subtle" },
};

/** Who asked to join the beta, oldest first: each is let in or declined with one press. */
function BetaList({ asked, on, reload }: { asked: BetaRequest[]; on: boolean; reload: () => Promise<void> }) {
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const waiting = asked.filter((r) => r.state === "waiting").length;
  const act = async (id: string, p: () => Promise<unknown>) => {
    setBusy(id);
    setError(null);
    try {
      await p();
      await reload();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(null);
    }
  };
  return (
    <Section
      title="Beta list"
      lead={`${waiting === 0 ? "Nobody is" : waiting === 1 ? "1 person is" : `${waiting} people are`} waiting. Someone you let in is emailed, and their next sign-in makes their account.${on ? "" : " The beta is off: nobody new can ask, and people let in can't join until it's on."}`}
    >
      {error && (
        <p role="alert" className="arrive mb-2 text-[12px] text-danger">
          {error}
        </p>
      )}
      {asked.length > 0 && (
        <div className={card}>
          {asked.map((r) => (
            <div key={r.id} className={`arrive flex flex-wrap items-center gap-3 border-t border-line px-4 py-2.5 transition-opacity duration-200 first:border-t-0 ${r.state === "declined" ? "opacity-60" : ""}`}>
              <span className="min-w-0 flex-1 leading-snug [overflow-wrap:anywhere] max-sm:basis-full">
                <span className="block text-[12.5px]">
                  {r.name || r.login || r.email}
                  {r.login && (
                    <a href={`https://github.com/${encodeURIComponent(r.login)}`} target="_blank" rel="noreferrer" className="ml-2 font-mono text-[11px] text-muted hover:text-fg">
                      {r.login}
                    </a>
                  )}
                </span>
                <span className="block text-[11px] text-subtle">
                  {r.name || r.login ? `${r.email} · ` : ""}
                  <span className={ASKED[r.state].tone}>{ASKED[r.state].label}</span> · asked {VIA[r.via]} {when(r.asked_at)}
                </span>
              </span>
              {r.state !== "approved" && (
                <button disabled={busy !== null} onClick={() => act(r.id, () => accountsApi.decideBeta(r.id, true))} className={btn}>
                  {busy === r.id ? "Working…" : "Let in"}
                </button>
              )}
              {r.state !== "declined" ? (
                <button disabled={busy !== null} onClick={() => act(r.id, () => accountsApi.decideBeta(r.id, false))} className={btn}>
                  Decline
                </button>
              ) : (
                <button disabled={busy !== null} title="Forget them: they can ask again" onClick={() => act(r.id, () => accountsApi.forgetBeta(r.id))} className={btn}>
                  Remove
                </button>
              )}
            </div>
          ))}
        </div>
      )}
    </Section>
  );
}

const STATE: Record<Tester["state"], { label: string; tone: string }> = {
  active: { label: "Active", tone: "text-muted" },
  waiting: { label: "Added, hasn't signed in yet", tone: "text-accent" },
  expired: { label: "Added more than 7 days ago", tone: "text-subtle" },
  outside: { label: "Stopped: not at an allowed domain", tone: "text-danger" },
  off: { label: "Turned off", tone: "text-subtle" },
};

function PeopleList({ users, invites, policy, me, reload }: { users: User[]; invites: Invite[]; policy: DomainPolicy; me: string; reload: () => Promise<void> }) {
  const [email, setEmail] = useState("");
  const [asAdmin, setAsAdmin] = useState(false);
  const [added, setAdded] = useState<{ email: string; url: string } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [open, setOpen] = useState<string | null>(null);
  const all = testers(users, invites, policy);
  const q = query.trim().toLowerCase();
  const shown = q ? all.filter((t) => [t.email, t.user?.name ?? "", t.user?.handle ?? ""].some((s) => s.toLowerCase().includes(q))) : all;
  const still = all.filter((t) => t.state === "waiting").length;
  const act = (p: Promise<unknown>) => {
    setError(null);
    return p.then(reload, (e) => setError(errorText(e)));
  };
  const sent = (r: { email: string; url: string }) => {
    setAdded({ email: r.email, url: r.url });
    return reload();
  };
  return (
    <Section
      title="People"
      lead={
        <>
          {users.length} {users.length === 1 ? "person has" : "people have"} an account{still > 0 ? `, and ${still} ${still === 1 ? "is" : "are"} still to sign in` : ""}. Someone you add signs in with their address alone: a link we
          mail them, or Google or GitHub with that address.
        </>
      }
    >
      <form
        className={`${card} flex flex-wrap items-center gap-2 p-3`}
        onSubmit={(e) => {
          e.preventDefault();
          setError(null);
          void accountsApi.invite(email.trim(), { admin: asAdmin }).then(
            (r) => {
              setEmail("");
              setAsAdmin(false);
              return sent(r);
            },
            (err) => setError(errorText(err)),
          );
        }}
      >
        <UserPlus className="size-4 text-muted" strokeWidth={1.5} />
        <input type="email" required value={email} onChange={(e) => setEmail(e.target.value)} placeholder={policy.domains.length === 1 ? `name@${policy.domains[0]}` : "their@email.com"} aria-label="Their email address" className={`${field} min-w-48 flex-1`} />
        <label className="flex items-center gap-1.5 text-[12px] text-muted">
          <input type="checkbox" checked={asAdmin} onChange={(e) => setAsAdmin(e.target.checked)} /> Admin
        </label>
        <button type="submit" disabled={!email.includes("@")} className={primary}>
          Add person
        </button>
      </form>
      {added && (
        <div key={added.email} className="arrive mt-2 rounded-lg border border-accent/40 bg-accent/[0.05] p-3 text-[12px] text-muted">
          Added <span className="text-fg">{added.email}</span>. They can sign in with that address now; if mail is set up they have this link too:
          <div className="mt-1.5 flex items-center gap-2">
            <span className="min-w-0 flex-1 truncate font-mono text-fg">{added.url}</span>
            <button type="button" onClick={() => void copyOrSay(added.url)} className={btn}>
              <Copy className="size-3.5" strokeWidth={1.5} /> Copy
            </button>
          </div>
        </div>
      )}
      {error && (
        <p role="alert" className="arrive mt-2 text-[12px] text-danger">
          {error}
        </p>
      )}
      {all.length > 8 && <input type="search" value={query} onChange={(e) => setQuery(e.target.value)} placeholder="Find by name, handle or address" aria-label="Find people" className={`${field} mt-3 w-full`} />}
      {shown.length === 0 ? (
        <p className="mt-3 text-[12.5px] text-subtle">{all.length === 0 ? "Nobody yet. Add the first person above." : "Nobody matches."}</p>
      ) : (
        <div className={`${card} mt-3`}>
          {shown.map((t) => (
            <div key={t.key} className="border-t border-line first:border-t-0">
              <div className={`arrive flex flex-wrap items-center gap-3 px-4 py-2.5 transition-opacity duration-200 ${t.state === "off" ? "opacity-60" : ""}`}>
                <span className={`min-w-0 flex-1 leading-snug [overflow-wrap:anywhere] ${t.user?.id === me ? "" : "max-sm:basis-full"}`}>
                  <span className="block text-[12.5px]">
                    {t.user ? t.user.name || t.user.handle : t.email}
                    {t.admin && <span className="ml-2 text-[11px] text-accent">admin</span>}
                  </span>
                  <span className="block text-[11px] text-subtle">
                    {t.user ? `${t.email} · ` : ""}
                    <span className={STATE[t.state].tone}>{STATE[t.state].label}</span>
                    {t.user?.last_active_at ? ` · last here ${when(t.user.last_active_at)}` : t.invite ? ` · added ${when(t.invite.created_at)}` : ""}
                  </span>
                </span>
                {t.invite && (
                  <>
                    <button onClick={() => act(accountsApi.resendInvite(t.invite!.id).then(sent))} className={btn}>
                      Send again
                    </button>
                    <button onClick={() => act(accountsApi.revokeInvite(t.invite!.id))} className={btn}>
                      Remove
                    </button>
                  </>
                )}
                {t.user && t.user.id === me && <span className="text-[11px] text-accent">You</span>}
                {t.user && t.user.id !== me && (
                  <>
                    <button onClick={() => setOpen(open === t.user!.id ? null : t.user!.id)} aria-expanded={open === t.user.id} className={btn}>
                      Tokens
                    </button>
                    <button
                      onClick={async () => {
                        const u = t.user!;
                        if (u.admin || (await confirmAction(`Make ${u.name || u.handle} an admin? They manage roll: people, tokens and every product.`, { action: "Make admin" })))
                          act(toDo(u.admin ? `Make ${u.name || u.handle} no admin any more` : `Make ${u.name || u.handle} an admin`, () => accountsApi.updateUser(u.id, { admin: !u.admin })));
                      }}
                      className={btn}
                    >
                      {t.user.admin ? "Remove admin" : "Make admin"}
                    </button>
                    <button
                      onClick={async () => {
                        const u = t.user!;
                        if (u.disabled || (await confirmAction(`Turn off ${u.name || u.handle}? They're signed out everywhere and their roll code tokens are revoked; turning them on again gives none of those back.`, { action: "Turn off", word: u.handle })))
                          act(toDo(u.disabled ? `Turn ${u.name || u.handle} on again` : `Turn ${u.name || u.handle} off`, () => accountsApi.updateUser(u.id, { disabled: !u.disabled })));
                      }}
                      className={`${btn} ${t.user.disabled ? "" : "text-danger"}`}
                    >
                      {t.user.disabled ? "Turn on" : "Turn off"}
                    </button>
                  </>
                )}
              </div>
              {t.user && open === t.user.id && <PersonCredentials user={t.user.id} name={t.user.name || t.user.handle} />}
            </div>
          ))}
        </div>
      )}
      <p className="mt-3 text-[12px] text-muted">
        Each person&apos;s security log and sessions, and the CSV export, are under People on{" "}
        <Link href="/dashboard/account" className="text-accent hover:underline">
          your account page
        </Link>
        .
      </p>
    </Section>
  );
}
