import { useEffect, useRef, useState } from "react";
import { Check, Ellipsis, Eye, EyeOff, X } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/agents/ui/menu";
import { confirmAction } from "@/components/confirm-dialog";
import { refreshNeedsYou } from "@/lib/home-waiting";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { openTeam } from "@/components/workspace/team";
import { ApiError } from "@/lib/roll-api";
import type { Environment, Item, Lasting, LastingTrust, RevealRequest, Review } from "@/lib/secrets-api";
import { agoMs } from "@/lib/time";
import { usePageAddress } from "../address";
import type { PageProps } from "../page";
import { Lost } from "../states";
import { Fact, Panel, ShownValue, Unread, useShown } from "../values";
import { sayWaits, useWaitsFor, useWhoCould } from "./approvers";
import { askNow, asksBefore, idOf, useApi, useOldAsk, type Ask, type Project } from "./data";
import { useServices } from "./used";
import { Takes } from "./takes";
import { replaces } from "./round";
import { useWho } from "./who";
import { didTo, either, first, hasMoved, listed, many, upper, when } from "./words";

/** What the address has for one: its environment and its id. */
export const askId = (a: Ask) => `${a.env}:${a.id}`;
/** It's this person's turn. */
export const forYou = (a: Ask) => (a.change ? a.change.state === "open" && a.change.waiting_on_you && a.change.may_review !== false : a.look.state === "open" && a.look.may_decide);
/** Somebody still has to do something about it. */
export const waiting = (a: Ask) => (a.change ? ["open", "approved"].includes(a.change.state) || (a.change.state === "rejected" && a.change.yours) : a.look.state === "open" || (a.look.state === "approved" && a.look.yours));

const verb = (items: readonly Item[]) => {
  const of = new Set(items.map((i) => (i.what.includes("deleted") ? "delete" : i.what.includes("added") ? "add" : i.what.some(hasMoved) ? "move" : again(i) ? "again" : "change")));
  return of.size === 1 ? [...of][0] : "change";
};
/** The same link once more, for somebody else to answer for: nothing that reads it notices. */
const again = (i: Item) => i.what.length === 1 && i.what[0] === "relinked";
/** What it's about, and what somebody wants with it. Never a value. */
function wants(a: Ask, env: string): { name: string; code: boolean; wish: string } {
  if (a.look) {
    const { keys, path, kind, lasting } = a.look;
    if (kind === "lasting") return { name: lasting?.name ?? "Lasting access", code: false, wish: lasting && once(lasting) ? `use ${env} for it once` : `let it keep reading ${env}` };
    return keys?.length === 1 ? { name: keys[0], code: true, wish: `see it in ${env}` } : { name: keys ? many(keys.length, "secret") : path === "/" ? "Every secret" : path.slice(1), code: false, wish: `see ${keys ? "them" : "what's in it"} in ${env}` };
  }
  const { items, action } = a.change;
  if (action === "delete_environment") return { name: env, code: false, wish: "delete this environment" };
  const one = items.length === 1;
  const [does, it] = [action === "rotate" ? "rotate" : verb(items), one ? "it" : "them"];
  return { name: one ? items[0].key : many(items.length, "secret"), code: one, wish: does === "again" ? `link ${it} again in ${env}` : `${does} ${it} in ${env}` };
}
/** What's made with it is made and done; everything else goes on reading. */
export const once = (l: Lasting) => l.registration === "bootstrap" || l.registration === "promote";
/** Who's asking, short enough for a button. */
const short = (who: string) => who.split("@")[0];
const now = (a: Ask, waitsFor: ReturnType<typeof useWaitsFor>) => {
  const state = a.change?.state ?? a.look?.state;
  return { open: forYou(a) ? "" : sayWaits(waitsFor(a)), approved: a.look ? `${a.yours ? "You" : "They"} can ${a.look.kind === "look" ? `see ${a.look.keys?.length === 1 ? "it" : "them"} once now` : "set it up once now"}` : "Approved, not applied yet", applied: "Applied", rejected: "Rejected", closed: "Taken back", stale: "Out of date", denied: "Refused", used: "Seen", expired: "Too late now", withdrawn: "Taken back" }[state!];
};

export function AskLine({ of, project, a, open, pick }: { of: Project; project: string; a: Ask; open?: boolean; pick: (id: string) => void }) {
  const who = useWho();
  const says = now(a, useWaitsFor(project, of));
  const { name, code, wish } = wants(a, of.envs.find((e) => e.slug === a.env)?.name ?? a.env);
  const Name = code ? "code" : "b";
  return (
    <div className="sk-fix" data-now={forYou(a) || undefined} data-open={open || undefined}>
      <i />
      <div>
        <button aria-expanded={open} onClick={() => pick(askId(a))}>
          <Name title={name}>{name}</Name>
        </button>
        <p>
          {a.yours ? "You asked to" : `${who(a.by)} ${waiting(a) ? "wants" : "asked"} to`} {wish}, {agoMs(a.at)}
          {says && `. ${says}`}
        </p>
      </div>
      <button className="sk-button sk-outline" onClick={() => pick(askId(a))}>
        {forYou(a) ? "Look" : "Open"}
      </button>
    </div>
  );
}

type Room = Pick<PageProps, "project" | "can"> & { of: Project };
/** What somebody asks for: the names, what follows, and the yes or no. */
export function AskView({ of, project, can, a, close }: Room & { a: Ask; close: () => void }) {
  const api = useApi(project.id);
  const who = useWho();
  const { go } = usePageAddress();
  const waitsFor = useWaitsFor(project.id, of);
  const services = useServices(project).value ?? [];
  const one = useShown();
  const [busy, setBusy] = useState(false);
  /** The reason that's being typed, and what it's for. */
  const [saying, say] = useState<"reject" | "skip">();
  const [why, setWhy] = useState("");
  const env = of.envs.find((e) => e.slug === a.env);
  const where = env?.name ?? a.env;
  const { name, code, wish } = wants(a, where);

  /** `done`, unless what ran says something else. */
  const act = async (run: () => Promise<unknown>, done: string, failed: string) => {
    setBusy(true);
    one.hide();
    try {
      const said = await run();
      // Whoever says the last yes is the one who can end the old one, and doesn't know it yet.
      const key = a.change && replaces(a.change);
      showNotice({ text: typeof said === "string" ? said : done, ...(key && { action: { label: "What's left", run: () => go({ place: null, ask: null, item: null, everywhere: key }) } }) });
      say(undefined);
      setWhy("");
    } catch (e) {
      noticeFailed(failed, e);
    }
    setBusy(false);
    of.changed();
    // Home and the sidebar count it too.
    void refreshNeedsYou(project.id);
  };
  const c = a.change;
  const l = a.look;
  const what = l?.keys?.length === 1 ? "it" : "them";
  const takeBack: typeof act = async (...how) => {
    // A change that waits for this yes can't go in without it.
    const stops = l?.held_by ? "A change that's waiting for it can't be applied then. Whoever asked for that has to ask again." : `It can't be used any more. To see ${what} again, somebody has to ask again.`;
    if (!(await confirmAction(`Take it back? ${stops}`, { action: "Take it back", danger: false }))) return;
    await act(...how);
  };
  const reviews = c?.reviews ?? [];
  const mayReview = !!c && !c.yours && (c.state === "open" || c.state === "rejected") && c.may_review !== false && c.waiting_on_you;
  const last = !!c && c.approvals + 1 >= c.approvals_needed;
  const maySkip = !!c && c.state === "open" && can.manage && env?.bypass?.length !== 0;
  // What it says is what came back: somebody else's no, or a second yes that's needed, still stands.
  const approve = (apply: boolean) =>
    act(
      async () => {
        const after = await api.review(a.env, a.id, "approve");
        if (after.state === "rejected") return "You approved it. Somebody else rejected it, so it doesn't go in";
        if (after.state !== "approved") return `You approved it. It needs ${many(Math.max(1, after.approvals_needed - after.approvals), "more yes", "more")}`;
        if (!apply) return "Approved. It's in once somebody applies it";
        await toDo(`Apply it in ${where}`, () => api.apply(a.env, a.id));
        return `Approved, and it's in ${where} now`;
      },
      "",
      "Couldn't approve it",
    );
  const seen = (i: Item) => () => {
    const at = i.path + i.key;
    if (one.now?.at === at) return one.hide();
    void toDo(`Show the new ${i.key} in ${where}`, () => api.requestValues(a.env, a.id, { key: i.key, path: i.path })).then(
      ([v]) => (v ? one.show(at, v.proposed ?? "", v.proposed_weak ? `Easy to guess: ${v.proposed_weak}` : undefined) : showNotice({ text: `You can't see ${i.key} there`, error: true })),
      (e) => noticeFailed("Couldn't open it", e),
    );
  };

  return (
    <Panel
      title={code ? <code title={name}>{name}</code> : name}
      close={close}
      tools={
        (maySkip || (c && c.state !== "applied" && c.state !== "closed" && (c.yours ? of.may(a.env) : can.manage))) && (
          <Menu>
            <MenuTrigger className="sk-button sk-icon" aria-label="More for this request">
              <Ellipsis />
            </MenuTrigger>
            <MenuPopup align="end">
              {maySkip && <MenuItem onClick={() => say("skip")}>Apply without approval</MenuItem>}
              <MenuItem
                variant="destructive"
                onClick={() =>
                  void confirmAction(c!.yours ? "Take it back? Nothing changes then, and nobody can approve it any more." : `Close what ${who(a.by)} asked for? They'd have to ask again.`, { action: c!.yours ? "Take it back" : "Close it", danger: false }).then((yes) => {
                    if (yes) void act(() => api.close(a.env, a.id), c!.yours ? "Taken back" : "Closed", "Couldn't close it");
                  })
                }
              >
                {c!.yours ? "Take it back" : "Close it"}
              </MenuItem>
            </MenuPopup>
          </Menu>
        )
      }
    >
      <div className="sk-scroll">
        <div className="sk-asked">
          <p>
            {a.yours ? "You asked to" : `${who(a.by)} ${waiting(a) ? "wants" : "asked"} to`} {wish}, {agoMs(a.at)}
          </p>
          {a.why && <blockquote>{a.why}</blockquote>}
        </div>
        {l && <Looks l={l} where={where} lasts={env?.lasting_days} />}
        {c && c.action !== "delete_environment" && (
          <ul className="sk-pasted">
            {c.items.map((i) => {
              const id = idOf(i.path, i.key);
              const s = of.secrets.find((s) => s.id === id);
              const cell = s?.cells[a.env];
              return (
                <li key={id + i.type}>
                  <div>
                    {s ? (
                      <button onClick={() => go({ place: null, item: id, ask: null })}>
                        <code title={id}>{i.key}</code>
                      </button>
                    ) : (
                      <code title={id}>{i.key}</code>
                    )}
                    {(cell || of.look(i.path)) && <small>{cell ? `Set ${when(cell.updated_at)}` : "Not there yet"}</small>}
                  </div>
                  <span data-bad={i.what.includes("deleted") || undefined}>{didTo(i)}</span>
                  {i.to_fp && !again(i) && c.state !== "applied" && of.opens(a.env) && (
                    <button className="sk-button sk-icon" title={one.now?.at === i.path + i.key ? "Hide" : "Show the new value"} aria-label={one.now?.at === i.path + i.key ? "Hide it" : `Show the new value of ${i.key}`} onClick={seen(i)}>
                      {one.now?.at === i.path + i.key ? <EyeOff /> : <Eye />}
                    </button>
                  )}
                  <ShownValue of={one} at={i.path + i.key} says="Recorded in Activity" />
                </li>
              );
            })}
          </ul>
        )}
        {c && waiting(a) && [...new Set(c.items.filter((i) => !again(i)).map((i) => i.path))].map((path) => <Takes key={path} services={services} envs={[a.env]} path={path} />)}
        {c && waiting(a) && c.items.some((i) => i.what.includes("relinked")) && (
          <p className="sk-note">{c.items.length === 1 ? "Linked again, as it is." : `${listed(c.items.filter((i) => i.what.includes("relinked")).map((i) => i.key))}: linked again, as it is.`} Whoever applies this answers for the link from then on.</p>
        )}
        {c?.state === "stale" && <p className="sk-wrong">{listed(c.items.map((i) => i.key))} changed after this was asked, so it can't be applied any more.</p>}
        {c?.outcome && <p className="sk-note">{upper(c.outcome)}</p>}
        {reviews.length > 0 && <ul className="sk-said">{reviews.map((r) => <Said key={r.by + r.at} r={r} name={who(r.person ?? r.by)} old={c!.state !== "applied" && r.verdict === "approve" && Date.now() - r.at > Math.min(...c!.gates.map((g) => g.approval_ttl_days)) * 86_400_000} />)}</ul>}

        {saying && c ? (
          <form
            className="sk-box"
            onSubmit={(e) => {
              e.preventDefault();
              if (saying === "reject") void act(() => api.review(a.env, a.id, "reject", why.trim() || undefined), "Rejected", "Couldn't reject it");
              else if (why.trim()) void act(() => toDo(`Apply it in ${where} without approval`, () => api.apply(a.env, a.id, why.trim())), `It's in ${where} now`, "Couldn't apply it");
            }}
            onKeyDown={(e) => {
              if (e.key !== "Escape") return;
              e.preventDefault();
              e.stopPropagation();
              say(undefined);
            }}
          >
            {saying === "skip" && <p>It goes in now, without anybody's yes. Your name and the reason stay in Activity.</p>}
            <span className="sk-typed">
              <input autoFocus data-words aria-label="Why" value={why} maxLength={500} placeholder={saying === "skip" ? "Why it can't wait" : "Why not (they'll see it)"} onChange={(e) => setWhy(e.target.value)} />
            </span>
            <div className="sk-actions">
              <button type="button" className="sk-button" onClick={() => say(undefined)}>
                Cancel
              </button>
              <button className="sk-button sk-outline" data-danger disabled={busy || (saying === "skip" && !why.trim())}>
                {saying === "skip" ? "Apply now" : "Reject"}
              </button>
            </div>
          </form>
        ) : mayReview ? (
          <div className="sk-actions">
            {c.state === "open" && (
              <button className="sk-button sk-start" disabled={busy} onClick={() => say("reject")}>
                Reject
              </button>
            )}
            {last && (
              <button className="sk-button sk-outline" disabled={busy} onClick={() => void approve(false)}>
                Approve
              </button>
            )}
            <button className="sk-button sk-primary" disabled={busy} onClick={() => void approve(last)}>
              {last ? "Approve and apply" : "Approve"}
            </button>
          </div>
        ) : l?.state === "open" && l.may_decide ? (
          <div className="sk-actions">
            <button className="sk-button sk-start" disabled={busy} onClick={() => void act(() => api.decideReveal(a.env, a.id, "deny"), "Refused", "Couldn't refuse it")}>
              Refuse
            </button>
            <button className="sk-button sk-primary" disabled={busy} onClick={() => void act(() => api.decideReveal(a.env, a.id, "approve"), l.kind === "look" ? `${first(who(l.person))} can see ${what} once now, within an hour` : `${first(who(l.person))} can set it up now, within an hour`, "Couldn't allow it")}>
              {l.kind === "look" ? `Let ${short(who(l.person))} see ${what}` : l.lasting && once(l.lasting) ? "Let it, once" : "Let it keep reading"}
            </button>
          </div>
        ) : (
          <div className="sk-actions sk-verdict">
            <span>
              {now(a, waitsFor)}
              {c?.state === "open" && c.approvals_needed > 1 && `, ${c.approvals} of ${c.approvals_needed}`}
            </span>
            {c?.state === "approved" && of.may(a.env) && (
              <button className="sk-button sk-primary" disabled={busy} onClick={() => void act(() => toDo(`Apply it in ${where}`, () => api.apply(a.env, a.id)), `It's in ${where} now`, "Couldn't apply it")}>
                Apply
              </button>
            )}
            {c?.state === "rejected" && c.yours && of.may(a.env) && (
              <button className="sk-button sk-outline" disabled={busy} onClick={() => void act(() => api.reopen(a.env, a.id), "Asked again", "Couldn't ask again")}>
                Ask again
              </button>
            )}
            {l?.state === "approved" && l.yours && l.keys?.length === 1 && (
              <button className="sk-button sk-primary" onClick={() => go({ place: null, item: idOf(l.path, l.keys![0]), ask: null })}>
                Open it
              </button>
            )}
            {l?.may_withdraw && (
              <button className="sk-button sk-outline" disabled={busy} onClick={() => void takeBack(() => api.decideReveal(a.env, a.id, "withdraw"), "Taken back. It can't be used any more", "Couldn't take it back")}>
                Take it back
              </button>
            )}
          </div>
        )}
      </div>
    </Panel>
  );
}
/** What goes on reading, what it reads and where that goes. `what`: the server's sentence for it, where there is one. */
export function Keeps({ lasting, where, name, what }: { lasting: Lasting; where: string; /** Who asks. */ name: string; what?: string }) {
  const reads = [...lasting.paths.map((p) => (p === "/" ? where : `${p.slice(1)} in ${where}`)), ...(lasting.keys ?? [])].join(", ");
  return (
    <div className="sk-facts">
      {what && !lasting.trust && <p>{upper(what)}</p>}
      {!what && lasting.name && <Fact name={KEEPS[lasting.registration] ?? "For"}><b>{lasting.name}</b></Fact>}
      {reads && <Fact name="Reads"><b>{reads}</b></Fact>}
      {lasting.to && (["identity", "bootstrap"].includes(lasting.registration) ? <Fact name="Can"><b>{may(lasting.to)}</b></Fact> : <Fact name="Goes to"><b>{lasting.to}</b></Fact>)}
      {lasting.trust && <Trust of={lasting.trust} />}
      {lasting.bound && <p className="sk-note">Not all of it is shown here, because an address can hold a password. A yes counts only for exactly what {name} asked for.</p>}
    </div>
  );
}
const KEEPS: Partial<Record<Lasting["registration"], string>> = { sync: "Sync", identity: "Signs in", bootstrap: "Machine for", backup: "Backup", gateway: "Gateway", hosts: "Secret", promote: "Copies", base: "Preview", preview: "Rule for previews" };
/** What a yes lets happen, and for how long: read before the button is pressed. */
function Looks({ l, where, lasts }: { l: RevealRequest; where: string; lasts?: number }) {
  const who = useWho();
  const name = l.yours ? "you" : who(l.person);
  const { lasting } = l;
  const open = l.state === "open";
  if (!lasting && l.keys?.length === 1 && !open && l.state !== "approved" && !l.by.startsWith("token:")) return null;
  return (
    <div>
      {!lasting && l.keys && l.keys.length > 1 && (
        <ul className="sk-pasted">
          {l.keys.map((k) => (
            <li key={k}>
              <code title={k}>{k}</code>
            </li>
          ))}
        </ul>
      )}
      {!lasting && !l.keys && <p className="sk-note">That's every secret in {l.path === "/" ? where : l.path.slice(1)}, and in the folders in it.</p>}
      {lasting && <Keeps lasting={lasting} where={where} name={name} what={l.what} />}
      {(open || l.state === "approved") && (
        <p className="sk-note">
          {l.held_by
            ? "A change waits for this. It counts until that's applied, 14 days at most."
            : !lasting
              ? `${open ? `Say yes, and ${name}` : first(name)} can open ${l.keys?.length === 1 ? "it" : "them"} one time, within an hour${open ? "" : ` of the yes, until ${new Date(l.expires_at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}`}. After that it takes a new yes.`
              : `${open ? `Say yes, and ${name}` : first(name)} can set this up one time, within an hour. ${once(lasting) ? "It can't be done again without a new yes." : lasts ? `Then it reads ${where} for ${lasts} days, and has to ask again.` : `Then it reads ${where} until somebody removes it.`}`}
        </p>
      )}
      {l.by.startsWith("token:") && <p className="sk-note">Asked with a token of theirs, {who(l.by)}. Only that token can use it.</p>}
    </div>
  );
}
/** What an identity's actions let it do. One without words here is shown as the server says it. */
const doing: Record<string, string> = { read: "see the names", reveal: "see the values", write: "change them", delete: "delete them", admin: "change the settings" };
const may = (actions: string) => {
  const all = actions.split(", ");
  return upper(listed([...(all.includes("read") && all.includes("reveal") ? ["see the names and the values"] : []), ...all.filter((a) => !(all.includes("read") && all.includes("reveal") && (a === "read" || a === "reveal"))).map((a) => doing[a] ?? a)]));
};
/** Who may log in as it: what somebody could have got wrong, or put there. */
function Trust({ of }: { of: LastingTrust }) {
  const rows: [string, string | undefined][] = [["Logs in from", of.issuer ?? (of.kind === "aws" ? "AWS" : of.kind === "machine" ? "One machine" : undefined)], ["As", of.subject], ["Meant for", of.audience], ...Object.entries(of.claims ?? {}), ["Only from", of.allowed_ips?.join(", ")], ["With the keys", of.keys]];
  return <>{rows.map(([name, value]) => value && <Fact key={name} name={name}><b>{value}</b></Fact>)}</>;
}

function Said({ r, name, old }: { r: Review; name: string; old: boolean }) {
  return (
    <li>
      {r.verdict === "approve" ? <Check /> : <X />}
      <span>
        {first(name)} {r.verdict === "approve" ? "approved it" : "rejected it"} {agoMs(r.at)}
        {old && ". That's too long ago to count"}
        {r.comment && <small>{r.comment}</small>}
      </span>
    </li>
  );
}

/** What's asked for while this page is open, and what became of the rest. */
export function Approvals({ of, project, can }: Room) {
  const { asked, go } = usePageAddress();
  const { value, error } = of.asks;
  /** What was read from before the newest, and how it goes on in each environment. */
  const [before, setBefore] = useState<{ rows: readonly Ask[]; next: Readonly<Record<string, string | undefined>>; busy?: boolean; wrong?: Error }>({ rows: [], next: {} });
  const all = value ?? [];
  const known = new Set(all.map(askId));
  // One that was here stays when it's no longer among what's read each time: the newest, and what waits.
  const seen = useRef(new Map<string, Ask>()).current;
  all.forEach((a) => seen.set(askId(a), a));
  const [now, setNow] = useState<ReadonlyMap<string, Ask>>(new Map());
  // A mail's link names one that may be older than all of these.
  const old = useOldAsk(project.id, value && asked.ask && !known.has(asked.ask) ? asked.ask : undefined);
  const past = new Map<string, Ask>();
  for (const a of [...before.rows, ...seen.values(), ...now.values()]) {
    const was = past.get(askId(a));
    // The latest that was read counts, but one that's done isn't undone by an older answer.
    if (!known.has(askId(a)) && !(was && !waiting(was) && waiting(a))) past.set(askId(a), a);
  }
  if (old.value && past.has(askId(old.value))) past.set(askId(old.value), old.value);
  // One that waited and isn't read with the others any more was most likely decided: it's read again, and isn't shown as waiting before that says so.
  const unsure = [...past.values()].filter(waiting);
  useEffect(() => {
    let gone = false;
    unsure.forEach((a) => void askNow(project.id, a.env, a.id).then((a) => !gone && setNow((m) => new Map(m).set(askId(a), a)), () => {}));
    return () => void (gone = true);
  }, [project.id, of.asks.at]); // eslint-disable-line react-hooks/exhaustive-deps
  const list = [...all, ...[...past].filter(([id, a]) => !waiting(a) || now.has(id) || !seen.has(id)).map(([, a]) => a)].sort((a, b) => b.at - a.at);
  const live = list.filter(waiting).sort((a, b) => Number(forYou(b)) - Number(forYou(a)));
  const done = list.filter((a) => !waiting(a));
  const open = list.find((a) => askId(a) === asked.ask) ?? old.value ?? (old.error ? undefined : past.get(asked.ask ?? ""));
  const more = of.envs.flatMap(({ slug: env }) => {
    const next = env in before.next ? before.next[env] : all.find((a) => a.env === env && a.next)?.next;
    return next ? [{ env, next }] : [];
  });
  const older = async () => {
    setBefore((b) => ({ ...b, busy: true, wrong: undefined }));
    try {
      const pages = await Promise.all(more.map((m) => asksBefore(project.id, m.env, m.next)));
      setBefore((b) => ({ rows: [...b.rows, ...pages.flatMap((p) => p.asks)], next: { ...b.next, ...Object.fromEntries(pages.map((p) => [p.env, p.next])) } }));
    } catch (e) {
      setBefore((b) => ({ ...b, busy: false, wrong: e as Error }));
    }
  };
  const pick = (ask: string) => go({ ask: asked.ask === ask ? null : ask }, !!asked.ask);
  if (!value) return error ? <Unread className="sk-none sk-middle" what="what's asked for" error={error} again={of.asks.again} /> : null;
  if (!all.length && !asked.ask) return <Nobody of={of} project={project} can={can} />;
  return (
    <div className="sk-overview" data-beside={open ? "item" : "rest"}>
      <section className="sk-list sk-asks" aria-label="Approvals">
        {!open && old.error && (old.error instanceof ApiError && old.error.status === 404 ? <Lost clear={() => go({ ask: null }, true)}>There's no such request here.</Lost> : <Unread what="this request" error={old.error} again={old.again} />)}
        {live.map((a) => <AskLine key={askId(a)} of={of} project={project.id} a={a} open={a === open} pick={pick} />)}
        {!live.length && <p className="sk-quiet">Nothing is waiting</p>}
        {done.length > 0 && <h2>Done</h2>}
        {done.map((a) => <AskLine key={askId(a)} of={of} project={project.id} a={a} open={a === open} pick={pick} />)}
        {before.wrong ? (
          <Unread what="what came before" error={before.wrong} again={older} />
        ) : (
          more.length > 0 && (
            <button className="sk-button sk-outline sk-before" disabled={before.busy} onClick={() => void older()}>
              {before.busy ? "Reading…" : "Show older"}
            </button>
          )
        )}
      </section>
      <aside className="sk-side">{open && <AskView key={askId(open)} of={{ ...of, changed: () => (of.changed(), void old.again()) }} project={project} can={can} a={open} close={() => go({ ask: null }, true)} />}</aside>
    </div>
  );
}

function Nobody({ of, project, can }: Room) {
  const api = useApi(project.id);
  const on = of.envs.filter((e) => e.approvals > 0);
  const could = useWhoCould(project.id);
  // One nobody could say yes in isn't offered.
  const able = of.envs.filter((e) => could(e.slug, e.approvers)?.most !== 0);
  const turnOn = async (e: Environment) => {
    const was = e.protected;
    const who = could(e.slug, e.approvers);
    const waits = who?.alone
      ? "What others change there waits for your yes. Nobody can approve what you change: you'd have to put it in without one, and say why."
      : `A change there waits until ${who?.others.length ? either(who.others) : "somebody else"} approves it. Nobody can approve their own.`;
    if (!(await confirmAction(`Ask for approval in ${e.name}? ${waits}${was ? "" : ` It protects ${e.name} too, so developers, checks and previews don't get its values.`}`, { action: "Turn on", danger: false }))) return;
    try {
      await api.policy(e.slug, { protected: true, approvals: 1 });
      showNotice({ text: `Changes in ${e.name} need a yes now`, action: { label: "Undo", run: () => void api.policy(e.slug, { protected: was, approvals: 0 }).then(of.changed, (x) => noticeFailed("Couldn't undo it", x)) } });
    } catch (x) {
      noticeFailed("Couldn't turn it on", x);
    }
    of.changed();
  };
  return (
    <div className="sk-none sk-middle">
      <div>
        Nobody is asking for anything
        <small>{on.length ? `A change in ${listed(on.map((e) => e.name))} shows up here until somebody approves it.` : can.manage ? (able.length ? "Changes save right away. To have somebody approve them first, turn it on for an environment." : "Changes save right away. For somebody to approve them first, there has to be another admin.") : "A change that needs somebody's approval shows up here."}</small>
        {!on.length && can.manage && !able.length && (
          <button className="sk-button sk-outline" onClick={(x) => openTeam({ what: "people" }, x.currentTarget)}>
            Add somebody
          </button>
        )}
        {!on.length && can.manage && able.length > 0 && (
          <Menu>
            <MenuTrigger className="sk-button sk-outline">Choose an environment</MenuTrigger>
            <MenuPopup align="center">
              {able.map((e) => (
                <MenuItem key={e.slug} onClick={() => void turnOn(e)}>
                  {e.name}
                </MenuItem>
              ))}
            </MenuPopup>
          </Menu>
        )}
      </div>
    </div>
  );
}
