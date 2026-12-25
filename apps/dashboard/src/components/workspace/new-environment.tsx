import { Check, Copy, TriangleAlert } from "lucide-react";
import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { appLogo } from "@/lib/app-logo";
import { appsApi, type Environment, type Quote, type Service } from "@/lib/apps-api";
import { PRODUCTION } from "@/lib/apps-services";
import { useKnown } from "@/lib/known";
import { previewsApi } from "@/lib/previews-api";
import { toDo } from "@/lib/reauth";
import { secretsApi, type Environment as Kept } from "@/lib/secrets-api";
import { canDo, type WorkspaceProject } from "@/lib/workspace-api";
import { secretsChanged } from "@/lib/workspace-secrets-card";
import { refreshInventory, useWorkspace } from "@/lib/workspace-store";
import { Select } from "../agents/ui/select";
import { ShellDialog as Dialog } from "../lazy-dialogs";
import { Face } from "../resource/face";
import { Admins } from "../resource/people";
import { money } from "../resource/spend";
import { envName } from "../resource/service/words";
import { useCopied } from "../resource/top-row";
import { Protected, stands, type Told } from "./environment-copies";
import type { Opened } from "./environment-open";
import { Item, main, quiet, text, toggled, type Went } from "./environment-rows";
import { touchedApp, touchedSecrets, UNSURE } from "./environment-undo";
import { anyCode, appsOf, bodyOf, dataFor, dataKeys, environmentsOf, has, makes, wrongName, type Ask, type Data, type Guarded, type Rule } from "./environments";
import type { May } from "./may";
import { few, some } from "./settings/words";
import { openTeam } from "./team/open";
import { trouble } from "./trouble";
import { lent, useAsks, useMyId } from "./team/role";

const SECRETS = "secrets";
const NONE = "-";
const field = "h-9 w-full rounded-lg border border-line-2 bg-canvas px-2.5 text-[13px] outline-none placeholder:text-subtle focus:border-accent/60";
/** An uploaded app waits for its files, which only the CLI sends. */
const uploads = (app: Service) => app.source.kind === "upload";

/** One environment in all of a project's apps at once, and in its Secrets: made first, and deployed when somebody says so. */
export function NewEnvironment({ project, services, secrets, may, nameOf, open, made: there, app: only, onClose, onChanged, look }: Opened & {
  project: WorkspaceProject;
  services: readonly Service[];
  /** What Secrets has by now. Undefined where they can't be read, or aren't run here. */
  secrets?: readonly Kept[];
  may: May;
  /** A card's name, by its key. */
  nameOf: (key: string) => string | undefined;
  onClose: () => void;
  /** The apps have it now, or not any more: read them again. */
  onChanged: () => void;
  look: { app: (service: string, env: string) => void; variables: (service: string, env: string) => void; secrets: (into: string, from: string) => void };
}) {
  const form = useId();
  const apps = appsOf(services);
  const places = environmentsOf(services).map((p) => p.name);
  // Only from where one of them has some, and they may open every value it copies.
  const readsOf = (to: readonly Service[]) =>
    places.filter((env) => {
      const from = to.filter((a) => has(a, env) && makes(a, may, ""));
      return from.length > 0 && from.every((a) => may.on(`service:${a.id}`, "reveal", env));
    });
  const [asked, setAsk] = useState<Ask>({ name: "", branch: "" });
  const [left, setLeft] = useState<ReadonlySet<string>>(new Set());
  const ticked = apps.filter((a) => !left.has(a.id));
  const reads = readsOf(ticked);
  const ask: Ask = { ...asked, from: reads.find((r) => r === asked.from) };
  const [went, setWent] = useState<Readonly<Record<string, Went>>>({});
  const [lacks, setLacks] = useState<Readonly<Record<string, NotCopied>>>({});
  /** It's there, by this popup or before it was opened. */
  const [made, setMade] = useState<string>();
  const [undoing, setUndoing] = useState(false);
  /** Why nothing was taken back, for all of them. */
  const [stays, setStays] = useState<string>();
  /** The apps that do without what they'd share with Production. */
  const [apart, setApart] = useState<ReadonlySet<string>>(new Set());
  /** The protected ones somebody said yes to a copy of, by what they were told. */
  const [told, setTold] = useState<Readonly<Record<string, Told | undefined>>>({});
  /** What the copies made here really hold, as the server said. */
  const [holding, setHolding] = useState<Readonly<Record<string, { whole: boolean; masked: boolean }>>>({});
  /** The apps that had one of that name before this popup made any. */
  const [had, setHad] = useState<string[]>([]);

  useEffect(() => {
    if (!open) return;
    const first = apps.filter((a) => a.id === only);
    setAsk({ name: "", branch: "", from: readsOf(first.length ? first : apps)[0] });
    setLeft(new Set(first.length ? [SECRETS, ...apps.flatMap((a) => (a.id === only ? [] : [a.id]))] : []));
    setApart(new Set());
    setTold({});
    setWent({});
    setLacks({});
    setHolding({});
    setStays(undefined);
    setMade(there);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- each time it opens
  }, [open]);

  const name = made ?? ask.name.replace(/-+$/, "");
  const wrong = name ? wrongName(name) : undefined;
  const kept = secrets?.find((k) => k.slug === name);
  const holds = !!secrets?.some((k) => k.secrets > 0);
  const keeps = holds && may.on(SECRETS, "admin");
  const at = (id: string) => went[id]?.at;
  const did = (id: string) => at(id) === "made" || at(id) === "sent";
  // A role somebody has for a while in one that isn't made yet: rolld's answer for a card only counts those there are.
  const [me, { now: held }] = [useMyId(), useAsks(project.id)];
  const borrowed = !!name && held.some((h) => lent(h) && h.user === me && !h.thing && h.environment === name);
  const allowed = (a: Service) => borrowed || makes(a, may, name);
  const already = (a: Service) => !!name && !did(a.id) && has(a, name);
  const rolldSays = (a: Service) => canDo(may.said, `service:${a.id}`, name || undefined, "write");
  /** Why an app doesn't get it. */
  const not = (a: Service): string | undefined => {
    if (already(a)) return "Has it already";
    if (allowed(a)) return;
    if (rolldSays(a) === "unread") return "roll couldn't read it just now";
    const { copied, shared } = dataFor([a], nameOf);
    const uses = [...copied.map((c) => c.what), ...shared.flatMap((s) => s.what)];
    return uses.length ? `An admin has to: it uses ${few(uses, 1)}` : "You may not add one";
  };
  const barred = made ? [] : apps.filter((a) => !already(a) && !allowed(a) && rolldSays(a) !== "unread");
  /** They can ask for the role that may, for a while. */
  const asks = barred.some((a) => rolldSays(a) === "ask");
  const askRole = () => {
    onClose();
    openTeam({ what: "role", ...(name && !wrong && { link: `?${new URLSearchParams({ elevate: "admin", for: "1h", env: name, reason: `To make the environment ${name}` })}` }) });
  };
  const goes = ticked.filter((a) => !not(a) && !did(a.id));
  /** Whoever gets it and uses an app that won't be there: its address answers nobody. */
  const missed = (a: Service) => (made || goes.includes(a) || already(a) ? [] : goes.filter((g) => g.links?.some((l) => l.kind === "service" && l.ref === a.id)).map((g) => g.name));
  const secretsToo = !!name && keeps && !kept && !left.has(SECRETS) && !did(SECRETS);
  const waits = made ? apps.filter((a) => (did(a.id) || (there === made && has(a, made))) && at(a.id) !== "sent" && !a.environments.some((e) => e.name === made && (e.latest || e.active))) : [];
  const sends = waits.filter((a) => !uploads(a) && may.deploys(`service:${a.id}`, name));
  // How the data is copied is the project's rule for its previews. Without previews here nothing masks a copy.
  const ws = useWorkspace();
  const bare = ws.status === "ready" && !!ws.off?.has("repo");
  const done = apps.filter((a) => did(a.id));
  const copies = dataFor([...goes, ...done], nameOf).copied.length > 0;
  const rule = useKnown<Rule>(open && !there && copies && !bare ? `/v1/previews/projects/${encodeURIComponent(project.id)}/settings#copies` : null, {
    // Its other settings can hold values: they aren't kept.
    read: () => previewsApi.settings(project.id).then(({ data, resources, masking, empty_environments }) => ({ data, resources, masking, empty_environments })),
  });
  const before = apps.filter((a) => (made ? had.includes(a.id) : !!name && has(a, name)));
  const data = dataFor(goes, nameOf, bare ? null : rule.value, dataKeys([...before, ...done]));
  /** Only who may open what's in Production lets an app use it from elsewhere: rolld refuses anybody else. */
  const lets = (id: string) => may.on(`service:${id}`, "reveal", PRODUCTION);
  const alone = (id: string) => data.shared.some((s) => s.id === id) && (apart.has(id) || !lets(id));
  const busy = undoing || Object.values(went).some((w) => w.at === "going");
  /** What a yes to a copy of it is about, as it stands now. */
  const now = (g: Guarded): Told => ({ name: wrong ? "" : name, branch: anyCode(g.apps) ? ask.branch : "", apps: g.apps.map((a) => a.name) });
  const whole = (g: Guarded) => g.may && stands(told[g.key], now(g));
  const guarded = (g: Guarded, choose?: (t: Told | undefined) => void) => {
    const is = choose ? undefined : holding[g.key];
    return <Protected key={g.key} of={{ ...g, masked: is?.masked ?? g.masked, elsewhere: may.said?.resources[g.key]?.members === false }} now={now(g)} project={project} whole={is?.whole ?? whole(g)} choose={choose} busy={busy} />;
  };
  const kepts = [...dataFor(done, nameOf, rule.value, dataKeys(before)).guarded.map((g) => guarded(g)), ...data.guarded.map((g) => guarded(g, (t) => setTold((all) => ({ ...all, [g.key]: t }))))];
  const failed = Object.values(went).some((w) => w.at === "failed");
  const undoable = Object.keys(went).filter(did);
  const undo = !!undoable.length && !undoable.some((id) => at(id) === "sent") && undoable.every((id) => may.on(id === SECRETS ? id : `service:${id}`, id === SECRETS ? "admin" : "delete", name));

  const say = (id: string, how: Went) => setWent((w) => ({ ...w, [id]: how }));
  const run = async (id: string, end: "made" | "sent", doing: () => Promise<unknown>) => {
    setStays(undefined);
    say(id, { at: "going" });
    try {
      await doing();
      say(id, { at: end });
      return true;
    } catch (e) {
      const { says: why, exact } = trouble(e, end === "sent" ? "roll couldn't deploy it just now." : "roll couldn't make it just now.");
      say(id, { at: "failed", why, exact });
      may.again();
      return false;
    }
  };
  const make = async () => {
    if (!name || wrong || busy || !(goes.length || secretsToo)) return;
    const full = data.guarded.filter(whole);
    const what = full.length ? `Copy everything in ${few(full.map((g) => g.what))} to ${name}` : ask.from ? `Copy ${envName(ask.from)}'s variables` : `Make ${name}`;
    const one = (a: Service) => run(a.id, "made", () => toDo(what, () => appsApi.putEnvironment(a.id, name, bodyOf(a, ask, alone(a.id), full.map((g) => g.key)))).then((e) => {
        setLacks((l) => ({ ...l, [a.id]: e?.not_copied ?? [] }));
        setHolding((h) => ({ ...h, ...Object.fromEntries(e?.data?.branches.map((b) => [`${b.kind}:${b.ref}`, { whole: !b.empty, masked: b.masked }]) ?? []) }));
      }));
    if (!made) setHad(before.map((a) => a.id));
    const all: boolean[] = [];
    // Its values first, so a deploy finds them.
    if (secretsToo) all.push(await run(SECRETS, "made", () => secretsApi(project.id).createEnvironment({ slug: name, name: envName(name) })));
    // The first by itself: a copy of what's in Production may ask who they are, and once is enough.
    const [first, ...rest] = goes;
    if (first) all.push(await one(first), ...(await Promise.all(rest.map(one))));
    if (all.some(Boolean)) setMade(name);
    if (secretsToo) secretsChanged();
    onChanged();
    await refreshInventory().catch(() => {});
  };
  const deploy = async () => {
    await Promise.all(sends.map((a) => run(a.id, "sent", () => appsApi.deploy(a.id, name))));
    onChanged();
    await refreshInventory().catch(() => {});
  };
  /** What was just made goes again, and what was typed is still there. Once somebody put something in it, anywhere, all of it stays. */
  const takeBack = async () => {
    setUndoing(true);
    setStays(undefined);
    for (const id of undoable) say(id, { at: "going" });
    const mine = undoable.filter((id) => id !== SECRETS);
    const inSecrets = (readers: string[]) => touchedSecrets(project.id, name, readers);
    const touched = await Promise.all(undoable.map((id) => (id === SECRETS ? inSecrets([...had, ...mine]) : touchedApp(id, name)).catch(() => UNSURE)));
    if (touched.some(Boolean)) {
      // What's true of all is said once, over them.
      const known = touched.map((why) => (why && why !== UNSURE ? `${why}.` : undefined));
      undoable.forEach((id, i) => say(id, { at: "made", why: known[i] }));
      setStays(known.some(Boolean) ? "It's used by now, so nothing was taken back." : `${UNSURE}, so nothing was taken back.`);
      onChanged();
      return setUndoing(false);
    }
    const remove = async (id: string) => {
      if (id !== SECRETS) return appsApi.removeEnvironment(id, name);
      // Looked at again, as the apps took a moment. Only for those that read it before is it told to go all the same.
      const since = await inSecrets(had);
      if (since) throw new Error(`${since}, so it stays`);
      return secretsApi(project.id).deleteEnvironment(name, had.length ? name : undefined);
    };
    const take = (ids: string[]) => Promise.allSettled(ids.map((id) => toDo(`Delete ${name}`, () => remove(id))));
    const order = [...mine, ...undoable.filter((id) => id === SECRETS)];
    // Secrets last: the apps read it.
    const gone = [...(await take(mine)), ...(await take(order.slice(mine.length)))];
    const still = Object.fromEntries(
      order.flatMap((id, i): [string, Went][] => {
        const how = gone[i];
        if (how.status === "fulfilled") return [];
        const { says: why, exact } = trouble(how.reason, "roll couldn't take it back just now.");
        return [[id, { at: "made", why, exact }]];
      }),
    );
    if (undoable.includes(SECRETS)) secretsChanged();
    onChanged();
    await refreshInventory().catch(() => {});
    setWent(still);
    const left = Object.keys(still).length;
    if (!left) setMade(undefined);
    else setStays(left < order.length ? "The rest was taken back." : "Nothing was taken back.");
    setUndoing(false);
  };

  // What couldn't be sent is in the way of nothing else, and pressing again sends only that.
  const next = made ? (goes.length && failed && !waits.some((a) => at(a.id) === "failed") ? "make" : sends.length ? "deploy" : undefined) : "make";
  const again = next === "deploy" ? sends.some((a) => at(a.id) === "failed") : failed;
  const word = busy ? "One moment…" : again ? "Try again" : next === "deploy" ? (sends.length > 1 ? `Deploy ${sends.length} apps` : `Deploy ${sends[0]?.name}`) : "Make it";
  const missing = ask.from ? apps.filter((a) => goes.includes(a) && !has(a, ask.from!)) : [];
  const shown = made && there === made ? apps.filter((a) => has(a, made)) : apps;
  const without = apps.filter((a) => at(a.id) === "failed" && !has(a, name));
  const lead = !made
    ? apps.some((a) => a.id === only)
      ? `For ${apps.find((a) => a.id === only)!.name}, and whatever else you tick.`
      : `For every app in ${project.name} at once.`
    : stays
      ? <span role="alert">{stays}</span>
      : without.length
      ? `${few(without.map((a) => a.name))} ${without.length > 1 ? "don't" : "doesn't"} have it yet.`
      : !waits.length
        ? apps.some((a) => did(a.id))
          ? "It's on its way."
          : apps.some((a) => has(a, made))
            ? "Secrets has it too now."
            : "Only Secrets has it so far."
        : sends.length || !apps.some((a) => at(a.id) === "sent")
          ? "Nothing runs in it until it's deployed."
          : `${few(waits.map((a) => a.name))} ${waits.length > 1 ? "wait" : "waits"} for files from your computer.`;

  // What had the keyboard went, with the form or as it waited: the next thing to press has it.
  const [go, shut] = [useRef<HTMLButtonElement>(null), useRef<HTMLButtonElement>(null)];
  useEffect(() => {
    const now = document.activeElement;
    if (!open || busy || (now && now !== document.body && now.getAttribute("role") !== "dialog")) return;
    if (Object.keys(went).length) (go.current ?? shut.current)?.focus();
  }, [open, busy, went]);

  return (
    <Dialog
      open={open}
      onClose={onClose}
      busy={busy}
      title={made ? `${made} is there` : "New environment"}
      lead={lead}
      footer={
        <>
          {made && undo && (
            <button type="button" onClick={() => void takeBack()} disabled={busy} className={`${quiet} mr-auto`}>
              Undo
            </button>
          )}
          <button ref={shut} type="button" onClick={onClose} disabled={busy} className={quiet}>
            {made ? "Close" : "Cancel"}
          </button>
          {next && (
            <button
              ref={go}
              key="go"
              type="button"
              onClick={() => void (next === "make" ? make() : deploy())}
              disabled={busy || (next === "make" && (!name || !!wrong || !(goes.length || secretsToo)))}
              className={main}
            >
              {word}
            </button>
          )}
        </>
      }
    >
      {!made && (
        <form
          id={form}
          className="grid gap-x-4 gap-y-3 pt-1 pb-4 sm:grid-cols-[132px_minmax(0,1fr)]"
          onSubmit={(e) => {
            e.preventDefault();
            void make();
          }}
        >
          <Row label="Name" for={`${form}-name`} under={wrong ?? (name && apps.length > 0 && apps.every((a) => has(a, name)) ? `Every app has ${name} already.` : undefined)} bad={!!wrong}>
            <input
              id={`${form}-name`}
              autoFocus
              value={asked.name}
              disabled={busy}
              onChange={(e) => setAsk({ ...asked, name: e.target.value.toLowerCase().replace(/\s+/g, "-") })}
              placeholder="staging"
              aria-invalid={!!wrong}
              aria-describedby={wrong ? `${form}-name-under` : undefined}
              autoComplete="off"
              spellCheck={false}
              className={`${field} font-mono text-[12.5px]`}
            />
          </Row>
          {anyCode(ticked) && (
            <Row label="Branch" for={`${form}-branch`} under={ask.branch ? "Every push to it deploys here." : "Without one it deploys by hand."}>
              <input id={`${form}-branch`} value={ask.branch} disabled={busy} onChange={(e) => setAsk({ ...asked, branch: e.target.value.trim() })} placeholder="None" autoComplete="off" spellCheck={false} className={`${field} ${ask.branch ? "font-mono text-[12.5px]" : ""}`} />
            </Row>
          )}
          {reads.length > 0 && (
            <Row label="Variables" under={ask.from ? `Its keys too, so ${name && !wrong ? name : "it"} signs in to the same things. Sealed ones aren't copied.` : undefined}>
              <Select label="Variables" title="" disabled={busy} value={ask.from ?? NONE} onChange={(v) => setAsk({ ...asked, from: v === NONE ? undefined : v })} options={[...reads.map((r) => ({ value: r, label: `The same as in ${envName(r)}` })), { value: NONE, label: "None" }]} />
            </Row>
          )}
          {/* Enter makes it, wherever the focus is. */}
          <button type="submit" hidden />
        </form>
      )}
      <ul className="divide-y divide-line border-y border-line text-[13px]">
        {shown.map((a) => {
          const why = not(a);
          const how = went[a.id];
          const waiting = made && waits.includes(a);
          return (
            <Item
              key={a.id}
              mark={<Face kind="service" logo={appLogo(a)} size={20} />}
              name={a.name}
              how={how}
              there={!how && !!name && has(a, name)}
              ticked={!left.has(a.id) && !why}
              fixed={!!why || busy || !!made}
              tick={(on) => setLeft(toggled(left, a.id, on))}
              says={
                how?.at === "sent" ? (
                  <button type="button" className={text} onClick={() => (onClose(), look.app(a.id, name))}>
                    Follow it
                  </button>
                ) : waiting && uploads(a) ? (
                  <Up command={`roll up -s ${a.name} -e ${made}`} />
                ) : how ? undefined : (why ?? (missing.includes(a) ? `Has no ${envName(ask.from!)}, so it starts with none` : missed(a).length ? `${few(missed(a), 1)} ${missed(a).length > 1 ? "use" : "uses"} it, and won't find it there` : undefined))
              }
              under={did(a.id) && !!lacks[a.id]?.length && <Lacks of={lacks[a.id]} set={may.on(`service:${a.id}`, "write", name) ? () => (onClose(), look.variables(a.id, name)) : undefined} />}
            />
          );
        })}
        {holds && (!made || kept || went[SECRETS]) && (
          <Item
            mark={<Face kind="secrets" size={20} />}
            name="Secrets"
            how={went[SECRETS]}
            there={!!kept && !went[SECRETS]}
            ticked={keeps && !left.has(SECRETS)}
            fixed={!keeps || busy || !!made}
            tick={(on) => setLeft(toggled(left, SECRETS, on))}
            says={
              kept?.secrets ? (
                `The apps get its ${some(kept.secrets, "value")}`
              ) : kept || did(SECRETS) ? (
                // Not before it's been read: Compare would show another one in its place.
                !made && !kept ? undefined : made && keeps && kept && secrets?.some((k) => k.slug !== name && k.secrets) ? (
                  <button type="button" className={text} onClick={() => (onClose(), look.secrets(name, secrets.find((k) => k.slug === (ask.from ?? PRODUCTION) && k.secrets)?.slug ?? secrets.find((k) => k.slug !== name && k.secrets)!.slug))}>
                    Fill it
                  </button>
                ) : (
                  "Nothing in it yet"
                )
              ) : !name || wrong || went[SECRETS] ? undefined : secretsToo ? (
                "Starts empty"
              ) : (
                `Has no ${name}, so the apps get none of its values`
              )
            }
          />
        )}
      </ul>
      {barred.length > 0 && (
        <p className="pt-3 text-[12.5px] leading-5 text-muted">
          <Admins project={project} role={asks ? askRole : undefined} className={text} />
        </p>
      )}
      {!made && <Costs all={apps} apps={goes} branch={anyCode(goes) ? ask.branch : ""} />}
      {made && kepts.length > 0 && <div className="grid gap-1.5 pt-3 text-[12.5px] leading-5 text-pretty text-muted">{kepts}</div>}
      {!made && <DataSays data={data} guarded={kepts} whole={data.guarded.filter(whole).length} name={wrong ? "" : name} unread={!!rule.error && !rule.value} ruled={!bare && !!rule.value} alone={alone} lets={lets} set={(id, on) => setApart(toggled(apart, id, !on))} busy={busy} />}
    </Dialog>
  );
}

/** The variables an app started without although the ones it was given have them, and why, as rolld said when it was made. */
type NotCopied = NonNullable<Environment["not_copied"]>;
function Lacks({ of, set }: { of: NotCopied; set?: () => void }) {
  return (
    <div className="grid gap-0.5 pl-[56px] text-[12.5px] leading-5 text-muted">
      {[...Map.groupBy(of, (v) => v.why)].map(([why, vars]) => (
        <p key={why} className="[overflow-wrap:anywhere]">
          {few(vars.map((v) => v.name))} {vars.length > 1 ? "weren't" : "wasn't"} copied: {why.replace(/\.$/, "")}.
        </p>
      ))}
      {set && (
        <button type="button" className={`${text} justify-self-start`} onClick={set}>
          Set {of.length > 1 ? "them" : "it"}
        </button>
      )}
    </div>
  );
}

/** What a price is counted from, so apps of one size are asked for once. */
const sizeOf = ({ run: { type, cpu, memory_mb, min_instances, max_instances, sidecars, schedule_scale } }: Service) => JSON.stringify({ type, cpu, memory_mb, min_instances, max_instances, sidecars, schedule_scale });
/** When its apps begin to run, and what they can cost then: each is as big as it is in Production. */
function Costs({ all, apps, branch }: { /** Those that can be ticked: all are asked for at once. */ all: readonly Service[]; apps: readonly Service[]; branch: string }) {
  const each = [...new Set(all.map(sizeOf))].sort();
  const { value } = useKnown<Quote[]>(each.length ? `/v1/apps/quote:${each.join()}` : null, { read: () => Promise.all(each.map((run) => appsApi.quote(JSON.parse(run)))) });
  if (!apps.length) return null;
  const quotes = value && apps.map((a) => value[each.indexOf(sizeOf(a))]);
  const always = quotes ? apps.filter((_, i) => quotes[i].month.least > 0).map((a) => a.name) : [];
  // One that works by the clock or through a list costs something with nobody there.
  const rests = quotes?.every((q, i) => apps[i].run.type === "web" && !q.month.least && !q.scheduled_idle_hour);
  return (
    // Two lines from the start: what's below doesn't move when the price is here.
    <p className="min-h-13 pt-3 text-[12.5px] leading-5 text-pretty text-muted">
      Nothing runs until it&apos;s deployed{branch && `, by hand or by a push to ${branch}`}.
      {quotes &&
        ` Then ${apps.length > 1 ? "its apps cost" : `${apps[0].name} costs`} at most ${money(quotes.reduce((n, q) => n + q.month.most, 0))} a month${
          rests ? `, and nothing while nobody uses ${apps.length > 1 ? "them" : "it"}` : always.length ? `. ${few(always)} ${always.length > 1 ? "run" : "runs"} all the time` : ""
        }.`}
    </p>
  );
}

function Row({ label, for: id, under, bad, children }: { label: string; for?: string; under?: string; bad?: boolean; children: ReactNode }) {
  return (
    <div className="contents">
      <label htmlFor={id} className="self-start text-[13px] text-muted sm:pt-2">
        {label}
      </label>
      <div className="max-sm:-mt-2">
        {children}
        {under && (
          <p id={id && `${id}-under`} role={bad ? "alert" : undefined} className={`mt-1.5 text-[12.5px] ${bad ? "text-danger" : "text-muted"}`}>
            {under}
          </p>
        )}
      </div>
    </div>
  );
}

/** Whose data it works with, before it's made. What would reach Production comes first, by itself. */
function DataSays({ data: { copied, left, shared }, guarded, whole, name, unread, ruled, alone, lets, set, busy }: {
  data: Data;
  /** A line for each that's protected. */
  guarded: ReactNode[];
  /** How many of those are copied all the same. */
  whole: number;
  /** As it was typed. Empty while there's none. */
  name: string;
  /** How the copies are made couldn't be read. */
  unread: boolean;
  /** It's the project's own rule that says so. */
  ruled: boolean;
  /** Whether an app does without what it would share. */
  alone: (id: string) => boolean;
  lets: (id: string) => boolean;
  set: (id: string, apart: boolean) => void;
  busy: boolean;
}) {
  if (!guarded.length && !copied.length && !left.length && !shared.length) return null;
  const copies = copied.length + whole;
  const it = name || "It";
  const by = (...hows: Data["copied"][number]["how"][]) => copied.filter((c) => hows.includes(c.how));
  const names = (of: Data["copied"]) => few(of.map((c) => c.what));
  const [full, part, plain, empty, unsaid] = [by("masked"), by("part"), by("unmasked"), by("empty"), by(undefined)];
  const masked = [...full, ...part];
  const kept = masked.reduce((n, c) => n + c.kept, 0);
  const without = shared.filter((s) => alone(s.id));
  return (
    <div className="grid gap-1.5 pt-3 text-[12.5px] leading-5 text-pretty text-muted">
      {shared
        .filter((s) => !alone(s.id))
        .map((s) => (
          <p key={s.id} className="flex gap-2 text-fg">
            <TriangleAlert aria-hidden="true" className="mt-[3px] size-3.5 shrink-0 text-danger" strokeWidth={1.5} />
            <span>
              {s.app} would use Production&apos;s own {few(s.what)}, which can&apos;t be copied. What it sends there from {name || "the new environment"} runs in Production.{" "}
              <button type="button" className={text} disabled={busy} onClick={() => set(s.id, true)}>
                Leave {few(s.what)} out
              </button>
            </span>
          </p>
        ))}
      {guarded}
      {plain.length > 0 && (
        <p className="text-fg">
          Production&apos;s data goes into {name ? `${name}'s` : "its"} copy of {names(plain)} unmasked.
        </p>
      )}
      {masked.length > 0 && (
        <p>
          {it} gets its own copy of {full.length > 0 && `${names(full)}, with all the data`}
          {full.length > 0 && part.length > 0 && ", and of "}
          {part.length > 0 && `${names(part)}, with some of the rows`}. Names, emails and whatever else looks like people&apos;s data are masked in {masked.length > 1 ? "them" : "it"}
          {kept > 0 && `, except ${some(kept, "column")} somebody chose to leave as ${kept > 1 ? "they are" : "it is"}`}.
        </p>
      )}
      {unsaid.length > 0 && (
        <p>
          {it} gets its own copy of {names(unsaid)}.{unread && ` roll couldn't look up whether Production's data is masked in ${unsaid.length > 1 ? "them" : "it"}.`}
        </p>
      )}
      {empty.length > 0 && (
        <p>
          {names(empty)} {empty.length > 1 ? "start" : "starts"} empty there.
        </p>
      )}
      {left.map((l) => (
        <p key={`${l.app} ${l.what}`}>
          {l.what} {l.rule ? "isn't copied for previews and new environments" : "can't be copied"}, so {l.app} starts without it.
        </p>
      ))}
      {without.map((s) => (
        <p key={s.id}>
          {s.app} starts without {few(s.what)}
          {lets(s.id) ? (
            <>
              .{" "}
              <button type="button" className={text} disabled={busy} onClick={() => set(s.id, false)}>
                Use Production&apos;s
              </button>
            </>
          ) : (
            ": only an admin lets it use Production's."
          )}
        </p>
      ))}
      {copies > 0 && <p>The {copies > 1 ? "copies are" : "copy is"} made right away, and count{copies > 1 ? "" : "s"} towards the month like any other data. What&apos;s in Production stays as it is.{ruled && " An admin sets what's copied and masked under Previews."}</p>}
    </div>
  );
}

function Up({ command }: { command: string }) {
  const [copied, copy] = useCopied();
  return (
    <button type="button" aria-label={copied ? "Copied" : `Copy ${command}`} onClick={() => copy(command)} className="inline-flex min-h-6 max-w-full items-center gap-1.5 rounded font-mono text-[12px] text-fg hover:underline">
      <span className="truncate">{command}</span>
      {copied ? <Check className="size-3.5 shrink-0 text-ok" strokeWidth={1.5} /> : <Copy className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} />}
    </button>
  );
}
