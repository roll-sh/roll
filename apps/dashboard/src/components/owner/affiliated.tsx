import { ChevronRight, Link2, Plus } from "lucide-react";
import { useCallback, useEffect, useState, type ReactNode } from "react";
import { Link } from "@/components/link";
import { loadOrgs, useOrgs } from "@/lib/org-scope";
import { orgsApi, type Affiliated, type AffiliateSide, type AffiliateTerms, type Affiliation, type AffiliationAsk, type Org } from "@/lib/orgs-api";
import { useSiteHost } from "@/lib/site";
import { Collapse } from "../agents/animated-height";
import { Dialog } from "../agents/ui/dialog";
import { confirmAction } from "../confirm-dialog";
import { LoadFailed } from "../loading";
import { AffiliateTermsForm, LINKED, termsDo, termsSaid } from "../orgs/affiliate-terms";
import { NewOrg } from "../orgs/new-org";
import { Portrait } from "../repo/avatar";
import { btn, Connecting, ErrorNote, primary } from "../ui";
import { useAction } from "../use-action";

type Named = { name: string; display_name: string };
const named = (o: Named) => o.display_name || o.name;
const day = (ms: number) => new Date(ms).toLocaleDateString(undefined, { month: "short", day: "numeric", year: "numeric" });
const people = (n: number) => `${n.toLocaleString("en-US")} ${n === 1 ? "person" : "people"}`;

/**
 * The orgs this one is affiliated with (docs/orgs.md, "Affiliated organisations"). One with others
 * under it lists them, each opening to what its link does; one that's under another shows that one.
 * Its owners change it: what does less counts at once, what does more waits for the other's owners.
 */
export function AffiliatedOrgs({ org }: { org: Org }) {
  const [at, setAt] = useState<Affiliated | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  const reload = useCallback(async () => {
    setAt(await orgsApi.affiliated(org.id));
    setFailed(null);
  }, [org.id]);
  const load = useCallback(() => void reload().catch((e: unknown) => setFailed(e instanceof Error ? e.message : String(e))), [reload]);
  useEffect(load, [load]);
  // Who's in which org can follow from any of it.
  const { busy, error, run } = useAction(async () => void (await Promise.all([reload(), loadOrgs()])));
  const [making, setMaking] = useState(false);
  const [linking, setLinking] = useState<AffiliateSide | null>(null);
  const [open, setOpen] = useState<string | null>(null);

  const site = useSiteHost();

  const owner = org.role == null || org.role === "owner";
  const me = named(org);
  if (!at) return failed ? <LoadFailed what="Affiliated organisations" error={failed} onRetry={() => (setFailed(null), load())} /> : <Connecting shape="lines" rows={3} label="Loading organisations…" />;

  const asked = at.asks.filter((a) => !a.sent);
  // What this org asked of one it's linked with shows at that one's switches.
  const waits = (o: Affiliation) => at.asks.find((a) => a.sent && a.linked && a.org === o.org) ?? null;
  const sent = at.asks.filter((a) => a.sent && !a.linked);
  const change = (o: Affiliation, to: Partial<AffiliateTerms>, parent: string, child: string) => async () => {
    if (!(await sure(o, to, parent, child))) return;
    void run(`change:${o.org}`, () => orgsApi.affiliate(org.id, o.org, to));
  };
  const end = async (o: Affiliation, parent: string, child: string) => {
    if (!(await confirmAction(`End the affiliation of ${child} and ${parent}? ${ends(o, parent, child)}`, { action: "End affiliation", danger: true }))) return;
    void run(`end:${o.org}`, () => orgsApi.unaffiliate(org.id, o.org));
  };
  const terms = (o: Affiliation, parent: string, child: string) => (
    <>
      <AffiliateTermsForm parent={parent} child={child} value={o} waits={waits(o)} waitsFor={named(o)} disabled={!owner || busy !== null} onChange={(to) => void change(o, to, parent, child)()} />
      <div className="flex flex-wrap items-center justify-between gap-3 border-t border-line py-3">
        <span className="text-[12.5px] text-subtle">Affiliated since {day(o.since)}</span>
        {owner && (
          <span className="flex gap-2">
            {waits(o) && (
              <button type="button" className={btn} disabled={busy !== null} onClick={() => void run("drop", () => orgsApi.dropAffiliationAsk(org.id, waits(o)!.id))}>
                Take back what you asked
              </button>
            )}
            <button type="button" className={btn} disabled={busy !== null} onClick={() => void end(o, parent, child)}>
              End affiliation
            </button>
          </span>
        )}
      </div>
    </>
  );
  const full = at.most !== undefined && at.orgs.length >= at.most;

  return (
    <>
      {asked.length > 0 && (
        <section aria-label="Waiting for your answer">
          <ul className="space-y-6">
            {asked.map((a) => (
              <Asked
                key={a.id}
                ask={a}
                me={me}
                owner={owner}
                busy={busy !== null}
                accept={() => void run("accept", () => orgsApi.acceptAffiliation(org.id, a.id))}
                decline={() => void run("decline", () => orgsApi.dropAffiliationAsk(org.id, a.id))}
              />
            ))}
          </ul>
        </section>
      )}
      {at.parent ? (
        <section aria-label={`Affiliated with ${named(at.parent)}`}>
          <div className="flex items-center gap-3 pb-3">
            <Portrait name={at.parent.name} size={36} org />
            <div className="min-w-0 flex-1">
              <h2>
                {me} is affiliated with{" "}
                <Link href={`/${at.parent.name}`} className="hover:text-accent">
                  {named(at.parent)}
                </Link>
              </h2>
              <p className="truncate text-[12.5px] text-muted">{people(at.parent.members)}</p>
            </div>
          </div>
          {terms(at.parent, named(at.parent), me)}
          <ErrorNote error={error} />
        </section>
      ) : (
        <section aria-label="Affiliated organisations">
          {/* Across from the page's name. */}
          <div className="os-tools">
            {owner && (
              <button type="button" className={btn} onClick={() => setLinking("child")}>
                <Link2 className="size-3.5" strokeWidth={1.5} /> Link one that exists
              </button>
            )}
            <button type="button" className={owner && asked.length > 0 ? btn : primary} disabled={full} title={full ? `${me}'s plan has room for ${at.most}` : undefined} onClick={() => setMaking(true)}>
              <Plus className="size-3.5" strokeWidth={1.75} /> New organisation
            </button>
          </div>
          {at.orgs.length === 0 && sent.length === 0 ? (
            <div className="max-w-xl text-[13.5px] leading-relaxed text-muted">
              <p>
                For a product or a brand that should have a name of its own. It&apos;s a whole organisation with its own address, such as <span className="font-mono text-[12.5px] text-fg">{site}/rocket</span>. {me} can pay for it, and {me}&apos;s people can be in
                it without an invite.
              </p>
              {owner && (
                <p className="mt-3">
                  Does {me} belong to a bigger organisation?{" "}
                  <button type="button" onClick={() => setLinking("parent")} className="rounded text-accent outline-none hover:underline focus-visible:underline">
                    Ask to be affiliated with it
                  </button>
                </p>
              )}
            </div>
          ) : (
            <ul className="divide-y divide-line">
              {at.orgs.map((o) => {
                const shown = open === o.org;
                return (
                  <li key={o.org}>
                    <button type="button" aria-expanded={shown} onClick={() => setOpen(shown ? null : o.org)} className="group -mx-3 flex w-[calc(100%+24px)] items-center gap-3 rounded-lg px-3 py-3 text-left outline-none transition-colors duration-150 hover:bg-fg/[0.03] focus-visible:ring-2 focus-visible:ring-accent/60">
                      <Portrait name={o.name} size={32} org />
                      <span className="min-w-0 flex-1">
                        <span className="flex items-baseline gap-2">
                          <span className="truncate text-[14px] font-medium">{named(o)}</span>
                          <span className="truncate font-mono text-[12px] text-subtle">{o.name}</span>
                        </span>
                        <span className="block text-[12.5px] text-muted sm:truncate">{termsSaid(o, me)}</span>
                      </span>
                      {waits(o) && <span className="shrink-0 text-[12.5px] text-accent max-sm:hidden">Waiting for a yes</span>}
                      <span className="shrink-0 text-[12.5px] text-subtle tabular-nums max-sm:hidden">{people(o.members)}</span>
                      <ChevronRight className={`size-3.5 shrink-0 text-subtle transition-transform duration-200 motion-reduce:transition-none ${shown ? "rotate-90" : ""}`} strokeWidth={1.5} />
                    </button>
                    <Collapse open={shown}>
                      <div className="pb-2 pl-11 max-sm:pl-0">
                        {terms(o, me, named(o))}
                        <p className="flex flex-wrap gap-x-4 gap-y-1 pb-2 text-[12.5px]">
                          <Link href={`/${o.name}`} className="text-accent hover:underline">
                            {named(o)}&apos;s page
                          </Link>
                          {o.role && o.role !== "member" && (
                            <Link href={`/${o.name}?tab=settings#people`} className="text-accent hover:underline">
                              Its people
                            </Link>
                          )}
                        </p>
                      </div>
                    </Collapse>
                  </li>
                );
              })}
              {sent.map((a) => (
                <li key={a.id} className="flex flex-wrap items-center gap-x-3 gap-y-2 py-3">
                  <Portrait name={a.name} size={32} org />
                  <span className="min-w-0 flex-1 basis-52">
                    <span className="flex items-baseline gap-2">
                      <span className="truncate text-[14px] font-medium">{named(a)}</span>
                      <span className="truncate font-mono text-[12px] text-subtle">{a.name}</span>
                    </span>
                    <span className="block text-[12.5px] text-muted">
                      {a.as === "parent" ? `You asked for ${me} to be affiliated with it. ` : ""}Waiting for one of its owners to say yes, until {day(a.expires_at)}
                    </span>
                  </span>
                  {owner && (
                    <button type="button" className={btn} disabled={busy !== null} onClick={() => void run("drop", () => orgsApi.dropAffiliationAsk(org.id, a.id))}>
                      Take back
                    </button>
                  )}
                </li>
              ))}
            </ul>
          )}
          {at.most !== undefined && at.orgs.length > 0 && (full || at.most < 10) && (
            <p className="mt-3 text-[12.5px] text-subtle">
              {at.orgs.length} of the {at.most} that {me}&apos;s plan has room for.
            </p>
          )}
          <ErrorNote error={error} />
        </section>
      )}
      <Dialog open={making} onClose={() => setMaking(false)} className="w-[min(600px,100%)]" title="New organisation" lead={`With a name and a page of its own, affiliated with ${me}.`}>
        <NewOrg
          under={org}
          onMade={(o) => {
            setMaking(false);
            setOpen(o.id);
            void reload().catch(() => {});
          }}
        />
      </Dialog>
      <LinkOne
        org={org}
        side={linking}
        both={at.orgs.length === 0}
        taken={[...at.orgs, ...sent].map((o) => o.org)}
        onClose={() => setLinking(null)}
        link={async (other, terms) => {
          await orgsApi.affiliate(org.id, other, terms);
          await Promise.all([reload(), loadOrgs()]);
        }}
      />
    </>
  );
}

/** What ending it changes for them. */
function ends(t: AffiliateTerms, parent: string, child: string): string {
  return [
    `Both keep their name, their page and everything in them.`,
    t.pays && `${child} goes to its own Free plan, and pays for what it uses from now on.`,
    t.access !== "none" && `${parent}'s people leave ${child}, except those who were invited to it.`,
  ]
    .filter(Boolean)
    .join(" ");
}

/** Asked first, where somebody loses something by it. */
function sure(o: Affiliation, to: Partial<AffiliateTerms>, parent: string, child: string): Promise<boolean> {
  if (to.pays === false) return confirmAction(`Stop paying for ${child}? It goes to its own Free plan, and pays for what it uses from now on. What it used until now stays on ${parent}'s bill.`, { action: "Stop paying" });
  if (to.access === "none") return confirmAction(`Take ${parent}'s people out of ${child}? Those who were invited to ${child} stay.`, { action: "Take them out", danger: true });
  if (to.access === "admins" && o.access === "everyone") return confirmAction(`Take ${parent}'s members out of ${child}? Its owners and admins stay, and so does everyone who was invited to ${child}.`, { action: "Take them out", danger: true });
  return Promise.resolve(true);
}

/** What another org asks, and what a yes does. */
function Asked({ ask: a, me, owner, busy, accept, decline }: { ask: AffiliationAsk; me: string; owner: boolean; busy: boolean; accept: () => void; decline: () => void }) {
  const them = named(a);
  const [parent, child] = a.as === "parent" ? [them, me] : [me, them];
  return (
    <li>
      <div className="flex items-start gap-3">
        <Portrait name={a.name} size={36} org />
        <div className="min-w-0 flex-1">
          <h2>
            <Link href={`/${a.name}`} className="hover:text-accent">
              {them}
            </Link>{" "}
            {a.linked ? `asks for more between it and ${me}` : a.as === "parent" ? `asks for ${me} to be affiliated with it` : `asks to be affiliated with ${me}`}
          </h2>
          <p className="mt-0.5 text-[12.5px] text-muted">
            {a.by ? `Asked by ${a.by}. ` : ""}Answer until {day(a.expires_at)}. If you say yes:
          </p>
          <ul className="mt-2 list-disc space-y-1 pl-4 text-[13px] marker:text-subtle">
            {termsDo(a, parent, child).map((s) => (
              <li key={s}>{s}</li>
            ))}
          </ul>
          {owner ? (
            <div className="mt-4 flex gap-2">
              <button type="button" className={primary} disabled={busy} onClick={accept}>
                Say yes
              </button>
              <button type="button" className={btn} disabled={busy} onClick={decline}>
                Decline
              </button>
            </div>
          ) : (
            <p className="mt-3 text-[12.5px] text-subtle">An owner of {me} answers this.</p>
          )}
        </div>
      </div>
    </li>
  );
}

const OWN = 6;

/** Linking two orgs that exist: which, which way round, and what the link does. Owners of both do it at once; anyone else's owners are asked. */
function LinkOne({ org, side, both, taken, onClose, link }: { org: Org; side: AffiliateSide | null; /** Either may be the other's. */ both: boolean; taken: string[]; onClose: () => void; link: (other: string, terms: AffiliateTerms & { as: AffiliateSide }) => Promise<void> }) {
  const site = useSiteHost();
  const { orgs } = useOrgs();
  const [as, setAs] = useState<AffiliateSide>("child");
  const [name, setName] = useState("");
  const [terms, setTerms] = useState(LINKED);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    if (!side) return;
    setAs(side);
    setName("");
    setTerms(LINKED);
    setError(null);
  }, [side]);
  const mine = orgs.filter((o) => o.id !== org.id && !taken.includes(o.id));
  const typed = name.trim().replace(/^.*\//, "").replace(/^@/, "").toLowerCase();
  const picked = mine.find((o) => o.name === typed);
  const other = picked ? named(picked) : typed || "the other one";
  const me = named(org);
  const [parent, child] = as === "parent" ? [other, me] : [me, other];
  const owns = picked?.role === "owner";
  const submit = async () => {
    if (!typed || busy) return;
    setBusy(true);
    setError(null);
    try {
      await link(typed, { ...terms, as });
      onClose();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  const way = (v: AffiliateSide, says: ReactNode) => (
    <label className="flex cursor-pointer items-center gap-2.5 py-1 text-[13px]">
      <input type="radio" name="way" checked={as === v} onChange={() => setAs(v)} className="accent-[var(--accent)]" />
      <span>{says}</span>
    </label>
  );
  return (
    <Dialog
      open={side !== null}
      onClose={onClose}
      busy={busy}
      className="w-[min(560px,100%)]"
      title={as === "parent" ? `Who is ${me} affiliated with?` : "Link an organisation that exists"}
      lead={as === "parent" ? "One of its owners has to say yes." : "It keeps its name, its page and everything in it. One of its owners has to say yes."}
      footer={
        <>
          <button type="button" onClick={onClose} className="h-8 rounded-lg px-3 text-[12.5px] text-muted hover:bg-fg/[0.05] hover:text-fg">
            Cancel
          </button>
          <button type="submit" form="link-org" disabled={!typed || busy} className="h-8 rounded-lg bg-fg px-3.5 text-[12.5px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40">
            {busy ? (owns ? "Linking…" : "Asking…") : owns ? "Link them" : "Ask its owners"}
          </button>
        </>
      }
    >
      <form
        id="link-org"
        onSubmit={(e) => {
          e.preventDefault();
          void submit();
        }}
      >
        <label className="flex h-10 items-center rounded-lg border border-line-2 bg-canvas pl-3 font-mono text-[13px] transition-colors focus-within:border-accent/60">
          <span className="shrink-0 text-subtle">{site}/</span>
          <input
            // eslint-disable-next-line jsx-a11y/no-autofocus -- the first thing asked
            autoFocus
            value={name}
            onChange={(e) => setName(e.target.value)}
            placeholder="nimbus"
            spellCheck={false}
            autoComplete="off"
            aria-label="The organisation's address"
            className="h-full min-w-0 flex-1 bg-transparent pr-3 outline-none placeholder:text-subtle max-sm:text-[16px]"
          />
        </label>
        {mine.length > 0 && (
          <div className="mt-2.5 flex flex-wrap items-center gap-1.5">
            <span className="mr-1 text-[12px] text-subtle">You&apos;re in</span>
            {mine.slice(0, OWN).map((o) => (
              <button
                key={o.id}
                type="button"
                aria-pressed={o === picked}
                onClick={() => setName(o.name)}
                className={`inline-flex h-7 items-center gap-1.5 rounded-lg border px-2 text-[12.5px] outline-none transition-colors focus-visible:ring-2 focus-visible:ring-accent/60 ${o === picked ? "border-accent/60 text-fg" : "border-line-2 text-muted hover:border-line-3 hover:text-fg"}`}
              >
                <Portrait name={o.name} size={16} org /> {named(o)}
              </button>
            ))}
          </div>
        )}
        {both && (
          <div role="radiogroup" aria-label="Which way round" className="mt-5">
            {way("child", `${typed ? other : "It"} is affiliated with ${me}`)}
            {way("parent", `${me} is affiliated with ${typed ? other : "it"}`)}
          </div>
        )}
        <div className="mt-3 border-t border-line pt-1">
          <AffiliateTermsForm parent={parent[0].toUpperCase() + parent.slice(1)} child={child} value={terms} onChange={(t) => setTerms({ ...terms, ...t })} />
        </div>
        <ErrorNote error={error} />
      </form>
    </Dialog>
  );
}
