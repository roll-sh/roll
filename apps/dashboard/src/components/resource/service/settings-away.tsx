import { useEffect, useRef, useState, type ReactNode } from "react";
import type { Grid } from "@roll/secrets/types";
import { useSession } from "@/lib/accounts-session";
import { appsApi, refused, SERVICE_NAME, type Environment, type Link, type Service, type SiteForm, type Transfer } from "@/lib/apps-api";
import { deployFunction } from "@/lib/apps-function";
import { env as envPath, PRODUCTION, svc } from "@/lib/apps-services";
import { useKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { useOrgs } from "@/lib/org-scope";
import { toDo } from "@/lib/reauth";
import { ApiError, callQuiet } from "@/lib/roll-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { manages } from "@/lib/workspace-members";
import { freeSpot, service as viewOf } from "@/lib/workspace-resources";
import { loadWorkspace, useWorkspace, workspace } from "@/lib/workspace-store";
import { cardHref, usePageAddress } from "../address";
import { opensPage } from "../page";
import { Line, Lines, Pick, Setting } from "../settings";
import { dateAt } from "../trace";
import { useLends } from "./links";
import { listed } from "./model";
import { givesAway, placeOf } from "./rights";
import { copyName, copyOf, type Settings } from "./settings-save";
import { Ask, Field, InPlace } from "./settings-parts";
import { useVars, type Vars } from "./vars";
import { envName, sentence } from "./words";

type Props = { s: Settings };
/** The first few, and how many more. */
const few = (all: string[], most = 4) => listed(all.length > most ? [...all.slice(0, most - 1), `${all.length - most + 1} more`] : all);
const either = (all: string[]) => few(all).replace(/ and (?!\d+ more)/, " or ");
const some = (n: number, one: string) => `${n} ${one}${n === 1 ? "" : "s"}`;
/** What the server said. A name it begins with stays as it is. */
const told = (e: Error, name: string) => (e.message.startsWith(name + " ") ? e.message : sentence(e.message));
const say = (...parts: (string | false | undefined | null)[]) => parts.filter(Boolean).join(" ");

/** Where it can go: a second one here, another project, somebody else's. */
export function Away({ s }: Props) {
  const { service, may } = s;
  const session = useSession();
  const { orgs } = useOrgs();
  // Without a session it's roll's own key, or a roll that asks nobody.
  const gives = givesAway(s.desk.project.owner, session.status === "signed_in" ? session.user : session.status === "anonymous" ? "operator" : undefined, orgs);
  const offers = useKnown<Transfer[]>(`${svc(service.id)}/transfers`, { every: 30_000 });
  const offer = offers.value?.find((t) => t.state === "pending");
  if (!may.manage) return offer ? <Offered s={s} offer={offer} again={offers.again} /> : null;
  return (
    <>
      <Duplicate s={s} />
      {offer ? (
        <Offered s={s} offer={offer} again={offers.again} />
      ) : (
        <>
          <Move s={s} />
          {offers.value && gives && <HandOver s={s} again={offers.again} />}
        </>
      )}
    </>
  );
}

/** What's opened under its setting. Escape closes it. */
function Panel({ label, close, children }: { label: string; close: () => void; children: ReactNode }) {
  const here = useRef<HTMLDivElement>(null);
  // The button that opened it is gone.
  useEffect(() => {
    if (document.activeElement === document.body) here.current?.focus({ preventScroll: true });
  }, []);
  return (
    <div
      className="ap-away"
      role="group"
      aria-label={label}
      tabIndex={-1}
      ref={here}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        close();
      }}
    >
      {children}
    </div>
  );
}
type Told = readonly [what: string, text: ReactNode, wrong?: boolean];
/** What somebody has to know before they press. What there's nothing to say about is left out. */
const Tells = ({ rows }: { rows: readonly Told[] }) => (
  <dl className="ap-tells">
    {rows.map(
      ([what, text, wrong]) =>
        text && (
          <div key={what} data-wrong={wrong || undefined}>
            <dt>{what}</dt>
            <dd>{text}</dd>
          </div>
        ),
    )}
  </dl>
);

function Duplicate({ s }: Props) {
  const [open, setOpen] = useState(false);
  return (
    <Setting name="Duplicate it" hint="A second one beside it, with the same settings and connections. Its domains and other environments stay here." control={!open && <button type="button" className="ls-button" onClick={() => setOpen(true)}>Duplicate</button>}>
      {open && <Copy s={s} close={() => setOpen(false)} />}
    </Setting>
  );
}
function Copy({ s: { service, desk }, close }: Props & { close: () => void }) {
  const { inventory } = useWorkspace();
  const of = useVars(desk);
  const from = desk.main ?? desk.app.name;
  const column = of.columns.find((c) => c.slug === from);
  const own = of.vars.filter((v) => v.from === "own" && v.cells[from]);
  const sealed = own.filter((v) => v.cells[from]?.sealed).map((v) => v.name);
  const sees = !!column && desk.can.in(placeOf(column.env)).contents;
  const opens = sees && own.length > sealed.length;
  const { lends } = useLends(desk);
  /** It adds and deletes files there, which only the bucket's admins hand on. */
  const less = (l: Link) => l.kind === "bucket" && l.access === "write" && !lends(l.kind, l.ref, "write");
  const reads = (of.links.value ?? []).filter(less).map((l) => l.ref);
  const { source } = service;
  // Its code can only be read by who may see what's in it.
  const written = source.kind === "upload" && !!source.function;
  const [withThem, take] = useState(true);
  const taken = new Set([...inventory.values()].filter((v) => v.kind === "service").map((v) => v.name));
  return (
    <InPlace
      verb="Duplicate"
      close={close}
      under={say(
        written ? (sees ? `The code of ${envName(from)} goes along, and it's deployed right away.` : "Its code isn't copied, since only admins can open it. The new one starts with an example.") : source.kind === "upload" ? "It waits for its files: drop its folder there, or run roll up." : "It's deployed right away.",
        own.length > 0 && !opens && "Its own variables aren't copied.",
        reads.length > 0 && `It only reads files in ${few(reads)}. An admin can let it add and delete them.`,
        opens && withThem && sealed.length > 0 && `${few(sealed)} ${sealed.length === 1 ? "is sealed, so you set it" : "are sealed, so you set them"} again there.`,
      )}
      save={async (said) => {
        const name = said("name").toLowerCase();
        if (!SERVICE_NAME.test(name)) return "Small letters, numbers and dashes, up to 32";
        if (taken.has(name)) return `There's a ${name} already`;
        const links = await appsApi.links(service.id);
        const values = opens && withThem ? await toDo(`Copy ${service.name}'s variables`, () => appsApi.reveal(service.id, from)) : undefined;
        const files = written && sees ? (await appsApi.functionFiles(service.id, from)).files : [];
        const at = freeSpot(desk.project.resources);
        const made = await appsApi.create({ ...copyOf(service, name, links.map((l) => (less(l) ? { ...l, access: "read" } : l)), values && { cells: own.map((v) => v.cells[from]!), values }), ...at });
        workspace.added(desk.project.id, viewOf(made), at.x, at.y);
        // It's there either way: whoever wants can bring the code over by hand.
        const went = !files.length || (await toDo(`Deploy ${made.name}`, () => deployFunction(made.id, PRODUCTION, files, `The code of ${service.name}`)).then(() => true, (e) => noticeFailed(`${made.name} is made, but without its code`, e)));
        const again = values && sealed.length > 0;
        if (went) showNotice({ text: again ? `${made.name} is made. Set ${few(sealed)} there` : `${made.name} is made` });
        desk.open("service:" + made.id, again ? { place: "variables" } : undefined);
      }}
    >
      <Field name="name" says="Its name" defaultValue={copyName(service.name, taken)} autoFocus />
      {opens && (
        <label className="ap-check">
          <input type="checkbox" checked={withThem} onChange={(e) => take(e.target.checked)} />
          With {envName(from)}'s variables
        </label>
      )}
    </InPlace>
  );
}

type Hold = { says: string; open: () => void };
type Tie = { id: string; name: string; /** The first variable its link gives it. */ link?: string; routes: { env: string; path: string }[] };
/** What ties it to where it is, each with the way to where that's undone. A private network and running sandboxes only the server knows, which says so when it's asked to go. */
function useHolds({ service, desk }: Settings, of: Vars, over: boolean): { holds: Hold[]; /** The apps that use it. */ users: string[] } | undefined {
  const { inventory } = useWorkspace();
  const project = desk.project.id;
  const ties = useKnown<Tie[]>(`/v1/apps/services?ties=${service.id}`, {
    every: 30_000,
    read: async () => {
      const others = (await callQuiet<Service[]>(`/v1/apps/services?project=${encodeURIComponent(project)}`)).filter((o) => o.id !== service.id && o.project === project);
      return Promise.all(
        others.map(async ({ id, name, links }) => {
          const uses = links?.some((l) => l.kind === "service" && l.ref === service.id);
          const [envs, all] = await Promise.all([callQuiet<Environment[]>(`${svc(id)}/environments`).catch(() => []), uses ? callQuiet<Link[]>(`${svc(id)}/links`) : []]);
          return { id, name, link: all.find((l) => l.kind === "service" && l.ref === service.id)?.vars[0], routes: envs.flatMap((e) => (e.routes ?? []).filter((r) => r.service === service.name).map((r) => ({ env: e.name, path: r.path }))) };
        }),
      );
    },
  });
  if (!ties.value || !of.links.value || !of.answers.value) return undefined;
  const visitors = (env: string) => ({ place: "settings", item: "visitors", env: env === desk.main ? null : env });
  const own = of.columns.flatMap(({ slug, env }) => (env.routes ?? []).map((r): Hold => ({ says: `${r.service} answers ${r.path} for it in ${envName(slug)}`, open: () => desk.go(visitors(slug)) })));
  const others = ties.value.flatMap((o) => o.routes.map((r): Hold => ({ says: `It answers ${r.path} for ${o.name} in ${envName(r.env)}`, open: () => desk.open("service:" + o.id, visitors(r.env)) })));
  const previews = service.environments.filter((e) => e.ephemeral);
  const users = ties.value.filter((o) => o.link).map((o) => o.name);
  if (over) return { users, holds: [...own, ...others, ...(previews.length ? [{ says: `${some(previews.length, "preview")} ${previews.length === 1 ? "is" : "are"} open`, open: () => desk.go({ place: "settings", item: "delete", env: previews[0].name }) }] : [])] };
  const holds = [
    ...of.links.value.map((l): Hold => ({ says: `It uses ${inventory.get(`${l.kind}:${l.ref}`)?.name ?? l.ref}`, open: () => desk.go({ place: "variables", item: l.vars[0] }) })),
    ...ties.value.flatMap((o): Hold[] => (o.link ? [{ says: `${o.name} uses it`, open: () => desk.open("service:" + o.id, { place: "variables", item: o.link }) }] : [])),
    ...own,
    ...others,
    ...of.vars.filter((v) => Object.values(v.cells).some((c) => c?.reference?.trim().startsWith("roll://"))).map((v): Hold => ({ says: `${v.name} points into this project's Secrets`, open: () => desk.go({ place: "variables", item: v.name }) })),
  ];
  return { users, holds };
}
const Held = ({ holds, says, close }: { holds: Hold[]; says: string; close: () => void }) => (
  <>
    <p className="ap-held">{says}</p>
    <Lines>
      {holds.map((h) => (
        <Line key={h.says}>
          <b data-wide>{h.says}</b>
          <span className="ls-gap" />
          <button type="button" className="ls-button" onClick={h.open}>
            Show it
          </button>
        </Line>
      ))}
    </Lines>
    <button type="button" className="ls-button" data-quiet onClick={close}>
      Close
    </button>
  </>
);

/** What goes with it wherever it goes, in words. `own`: the variables roll apps keeps for it, which go too. */
const goods = (s: Settings, of: Vars) => ({
  own: of.vars.filter((v) => Object.values(v.cells).some((c) => (c?.source === "service" || c?.source === "reference") && !c.reference?.trim().startsWith("roll://"))).map((v) => v.name),
  domains: of.columns.flatMap((c) => c.env.domains.filter((d) => d.kind === "custom").map((d) => d.hostname)),
  disk: !!s.service.run.volume,
});
/** The project's Secrets it runs with, by environment. Its own folder there stays there too. */
const secretsOf = (of: Vars) => of.columns.map((c) => ({ slug: c.slug, names: of.vars.filter((v) => v.cells[c.slug]?.source === "secret").map((v) => v.name) }));

function Move({ s }: Props) {
  const { desk } = s;
  const { projects } = useWorkspace();
  const places = projects.filter((p) => p.id !== desk.project.id && (p.owner ?? "") === (desk.project.owner ?? "") && manages(p.role));
  const [open, setOpen] = useState(false);
  const [id, choose] = useState<string>();
  const to = places.find((p) => p.id === id) ?? places[0];
  return (
    <Setting
      name="Move to another project"
      hint={places.length ? "With its variables, domains and past deploys. Databases and buckets stay here." : "You don't manage another project it could go to."}
      control={to && (open ? <Pick label="Which project" value={to.id} options={places.map((p) => [p.id, p.name] as const)} onChange={choose} /> : <button type="button" className="ls-button" onClick={() => setOpen(true)}>Move it…</button>)}
    >
      {open && to && <MoveTo key={to.id} s={s} to={to} close={() => setOpen(false)} />}
    </Setting>
  );
}
function MoveTo({ s, to, close }: Props & { to: WorkspaceProject; close: () => void }) {
  const { service, desk } = s;
  const { leave } = usePageAddress();
  const of = useVars(desk);
  const ties = useHolds(s, of, false);
  const [sure, ask] = useState(false);
  /** The names it has in its Secrets. Nothing is opened, and who may not see them hears nothing. */
  const theirs = useKnown<Record<string, string[]> | "hidden">(`names in ${to.id}`, {
    read: () =>
      callQuiet<Grid>(`/v1/secrets/projects/${encodeURIComponent(to.id)}/grid?path=${encodeURIComponent("/")}`).then(
        (g) => Object.fromEntries(g.environments.map((e) => [e, g.rows.filter((r) => r.cells[e]).map((r) => r.key)])),
        () => "hidden" as const,
      ),
  });
  const title = `Move ${service.name} to ${to.name}`;
  if (!ties || !theirs.value) return <Panel label={title} close={close}>One moment…</Panel>;
  const { holds } = ties;
  if (holds.length)
    return (
      <Panel label={title} close={close}>
        <Held holds={holds} says={`It can't move yet. Undo ${holds.length === 1 ? "this" : "these"} first, move it, then connect it to what ${to.name} has.`} close={close} />
      </Panel>
    );
  const { own, domains, disk } = goods(s, of);
  const secrets = secretsOf(of);
  const gets = [...new Set(secrets.flatMap((e) => e.names))].sort();
  const names = theirs.value;
  /** What it runs with here and wouldn't there, by the environments that's so in. */
  const lacks = new Map<string, string[]>();
  if (names !== "hidden")
    for (const n of gets) {
      const where = secrets.filter((e) => e.names.includes(n) && !names[e.slug]?.includes(n)).map((e) => envName(e.slug));
      if (where.length) lacks.set(where.length === secrets.length ? "" : listed(where), [...(lacks.get(where.length === secrets.length ? "" : listed(where)) ?? []), n]);
    }
  const missing = [...lacks.values()].flat().length;
  const live = service.environments.filter((e) => e.active && !e.ephemeral).map((e) => envName(e.name));
  const { run } = service;
  const gap = (run.volume && !run.volume.shared) || run.rollout?.overlap === false;
  const rows: Told[] = [
    ["Goes along", `${sentence(listed([own.length > 0 && `its ${some(own.length, "variable")}`, domains.length > 0 && few(domains), "its environments", "past deploys", "logs", disk && "the files on its disk"].filter((x) => x !== false)))}.`],
    ["Stays here", `What it cost so far. From then on its cost counts for ${to.name}.`],
    ["Who can open it", `Everybody in ${to.name}, by their role there. Whoever is only in ${desk.project.name} can't any more.`],
    [
      "What changes",
      say(
        live.length > 0 && `It restarts in ${few(live)}, with the version that's live now.`,
        live.length > 0 && (gap ? "Nobody gets an answer until it's up again." : run.type === "web" && "The old one answers until the new one is up."),
        service.environments.some((e) => e.ephemeral) && "Its previews may get new addresses.",
        !!desk.app.alerts.value?.some((a) => a.service === service.id) && `Its open alerts close, and come back in ${to.name} if something is still wrong.`,
      ),
    ],
    ["Its Secrets", gets.length > 0 && (names === "hidden" ? `It gets ${few(gets)} from ${to.name} from then on, if ${to.name} has ${gets.length === 1 ? "it" : "them"}. You can't see its Secrets, so ask there first.` : missing < gets.length && `It gets ${few(gets.filter((n) => ![...lacks.values()].flat().includes(n)))} from ${to.name} from then on.`)],
    [
      "Missing there",
      missing > 0 && (
        <>
          {[...lacks].map(([where, n]) => `${to.name} has no ${either(n)}${where && ` in ${where}`}.`).join(" ")} {service.name} will run without {missing === 1 ? "it" : "them"}.{" "}
          <button type="button" className="ap-goes" onClick={() => leave(opensPage("secrets") ? cardHref(to.id, "secrets") : `/dashboard/projects/${to.id}/secrets`)}>
            Open {to.name}'s Secrets
          </button>
        </>
      ),
      true,
    ],
  ];
  return (
    <Panel label={title} close={close}>
      <Tells rows={rows} />
      <InPlace
        verb={sure ? "Move it anyway" : `Move to ${to.name}`}
        close={close}
        save={async () => {
          let done;
          try {
            done = await toDo(`Move ${service.name} to ${to.name}`, () => appsApi.move(service.id, to.id, sure || gets.length ? "switch" : undefined));
          } catch (e) {
            if (!(e instanceof ApiError) || e.status >= 500) return `roll didn't say whether it moved. Look in ${to.name} before you try again.`;
            if (refused(e, "secrets_switch")) ask(true);
            return `Nothing has moved. ${told(e, service.name)}`;
          }
          const [failed] = done.failed;
          showNotice(failed ? { text: `${service.name} is in ${to.name}, but didn't restart in ${envName(failed.environment)}: ${failed.error}`, error: true } : { text: `${service.name} is in ${to.name} now` });
          await loadWorkspace().catch(() => {});
          leave(`/dashboard/projects/${to.id}?card=service:${service.id}`);
        }}
      >
        {null}
      </InPlace>
    </Panel>
  );
}

function HandOver({ s, again }: Props & { again: () => Promise<void> }) {
  const [open, setOpen] = useState(false);
  return (
    <Setting name="Hand it over to somebody else" hint="To a project of another person or team. It can't be taken back once they accept." control={!open && <button type="button" className="ls-button" onClick={() => setOpen(true)}>Hand it over…</button>}>
      {open && <Over s={s} again={again} close={() => setOpen(false)} />}
    </Setting>
  );
}
function Over({ s, again, close }: Props & { again: () => Promise<void>; close: () => void }) {
  const { service, desk } = s;
  const { projects, inventory } = useWorkspace();
  const of = useVars(desk);
  const ties = useHolds(s, of, true);
  const forms = useKnown<number>(`${svc(service.id)}/forms`, { read: () => Promise.all(service.environments.map((e) => callQuiet<SiteForm[]>(`${envPath(service.id, e.name)}/forms`).catch(() => []))).then((all) => all.flat().reduce((n, f) => n + f.submissions, 0)) });
  const title = `Hand ${service.name} over`;
  if (!ties || forms.value === undefined) return <Panel label={title} close={close}>One moment…</Panel>;
  const { holds, users } = ties;
  if (holds.length)
    return (
      <Panel label={title} close={close}>
        <Held holds={holds} says={`It can't be handed over as long as ${holds.length === 1 ? "this is" : "these are"} there.`} close={close} />
      </Panel>
    );
  const { own, domains, disk } = goods(s, of);
  const uses = (of.links.value ?? []).map((l) => inventory.get(`${l.kind}:${l.ref}`)?.name ?? l.ref);
  const shared = secretsOf(of).some((e) => e.names.length);
  const { source } = service;
  const envs = of.columns.map((c) => c.env);
  const logins = [(service.git_login || service.github) && "Git", service.registry && "its image"].filter((x): x is string => !!x);
  const rows: Told[] = [
    [
      "They get",
      <>
        {sentence(listed([own.length > 0 && `its ${some(own.length, "variable")} with their values`, "its past deploys with what was built", disk && "the files on its disk and their backups", forms.value > 0 && "what people sent through its forms", "its logs"].filter((x) => x !== false)))}, which can hold what your visitors sent. <b>Only do it if they may read all of that.</b>
      </>,
    ],
    ["Stays with you", `${sentence(listed([uses.length > 0 && few(uses), shared && "this project's Secrets", logins.length > 0 && `your login for ${listed(logins)}`, source.kind === "repo" && `the code in ${source.repo}`, "what it cost so far"].filter((x) => x !== false)))}.`],
    [
      "When they accept",
      say(
        "It stops in every environment until they start it.",
        domains.length > 0 && `${few(domains)} ${domains.length === 1 ? "stops answering until they prove it's" : "stop answering until they prove they're"} theirs.`,
        users.length > 0 && `${few(users)} can't use it any more.`,
        envs.some((e) => e.private) && "Its passwords and access links stop working.",
        envs.some((e) => e.hook) && "Its deploy addresses stop working.",
        source.kind === "git" && "Pushes don't deploy until they choose a branch.",
      ),
    ],
    ["Who says yes", "An admin of their project, within 7 days. Until then nothing changes and you can take it back. After that only they can give it back."],
  ];
  return (
    <Panel label={title} close={close}>
      <Tells rows={rows} />
      <InPlace
        verb="Offer it"
        close={close}
        save={async (said) => {
          const to = said("to");
          if (!/^prj_\w+$/.test(to)) return "It starts with prj_. They find it in their project's settings";
          const known = projects.find((p) => p.id === to);
          if (to === desk.project.id) return "That's this project";
          if (known && (known.owner ?? "") === (desk.project.owner ?? "")) return `${known.name} has the same owner. Move it there instead`;
          if (said("name") !== service.name) return `Type ${service.name} to offer it`;
          try {
            await toDo(title, () => appsApi.offerTransfer(service.id, to));
          } catch (e) {
            if (e instanceof ApiError && e.status < 500) return `Nothing was offered. ${told(e, service.name)}`;
            throw e;
          }
          await again();
        }}
      >
        <Ask what="Their project's id">
          <Field name="to" says="prj_…" aria-label="Their project's id" />
        </Ask>
        <Ask what={`Type ${service.name}`}>
          <Field name="name" says={service.name} aria-label={`Type ${service.name} to confirm`} />
        </Ask>
      </InPlace>
    </Panel>
  );
}

/** It's somebody else's to accept. Everything runs as before until they do. */
function Offered({ s: { service, may, act }, offer, again }: Props & { offer: Transfer; again: () => Promise<void> }) {
  const { projects } = useWorkspace();
  const known = projects.find((p) => p.id === offer.to_project);
  return (
    <Setting
      name={`Offered to ${known?.name ?? offer.to_project}`}
      hint={say(`An admin there can accept it until ${dateAt(offer.expires_at / 1000)}. Nothing changes before that.`, !known && "roll can't tell you whose project that is, so check the id with them.")}
      control={
        may.manage && (
          <button type="button" className="ls-button" onClick={() => act(() => appsApi.cancelTransfer(offer.id).then(again), `${service.name} stays here`, `Take back the offer of ${service.name}`)}>
            Take it back
          </button>
        )
      }
    />
  );
}
