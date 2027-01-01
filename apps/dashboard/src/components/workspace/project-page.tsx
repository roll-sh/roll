import { useTitle } from "@/lib/use-title";
import { useLocation, useNavigate, useRouter } from "@tanstack/react-router";
import { Suspense, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import type { Finding, Overview } from "@/lib/secrets-api";
import { setKnown, useKnown } from "@/lib/known";
import type { Upstream } from "@/lib/mcp-gateway-api";
import { ApiError } from "@/lib/roll-api";
import type { Search } from "@/lib/search";
import { RESOURCE_KINDS, workspaceApi, type ResourceKind, type RoleRules, type WorkspaceProject } from "@/lib/workspace-api";
import { CARD_H, CARD_W, freeSpot, GAP_X, mcpUpstream, missing, outsideWhy, resourceKey, service as serviceView, spotAt, spotNear, spotWithin, trafficLines, untangle, withProvisioning, type ResourceView } from "@/lib/workspace-resources";
import { onSecretsChanged, secretsSpot } from "@/lib/workspace-secrets-card";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { ciView, onGithub } from "@/lib/ci-ran";
import { keepUp, loadWorkspace, PlaceError, readEarly, useWorkspace, workspace, workspaceState, type Staged, type WorkspaceState } from "@/lib/workspace-store";
import { useProjectServices, useProjectTraffic } from "../apps/live";
import { mainEnvironment, PRODUCTION } from "@/lib/apps-services";
import { appsApi, type Link, type Service } from "@/lib/apps-api";
import { filesFromDrop } from "@/lib/bundle";
import { ProjectDrift, useProjectDrift } from "../apps/project-drift";
import { filesSaid, LINKABLE, useAccessKnown, type FileAccess } from "@/lib/linkable";
import { AppShell } from "../app-shell";
import { SkeletonCrumb, SkeletonList } from "../loading";
import { onDemand, useWarm } from "../on-demand";
import { useMarkBusy } from "../mark-state";
import { useKept } from "../agents/ui/kept";
import { Canvas, CardMenuAt, type Hands, type Marks, type Move, type Note } from "./canvas";
import type { Card } from "./canvas/cards";
import { forgetVars } from "./canvas/vars";
import { useNarrow } from "@/lib/use-narrow";
import { toAsk, useLooks, withLook } from "./looks";
import { Inspector, ResourceMenu, ResourceSheet } from "./inspector";
import type { Making } from "./make-popup";
import { CiSheet, MakePopup, NewMcpServerSheet, NewRepoSheet, NewServiceSheet } from "./make-sheets";
import type { Adding, Lands } from "./add";
import { AddComing, type Early } from "./add/coming";
import { Joined } from "./team/joined";
import { ChangedSince, HaltedLine, inColumn, openTeam, PeopleButton, Team, TeamColumn, useTeamOnCards, useTeamOpen } from "./team";
import { useMay } from "./may";
import { closeEnvironment, closePromote, openEnvironment, openPromote, useEnvironmentOpen, usePromoteOpen } from "./environment-open";
import { appsOf, makes, promotes } from "./environments";
import { asksSettings, closeSettings, openSettings } from "./settings/open";
import { Sections as Settings, SettingsOver } from "./settings/over";
import { useUnset } from "./unset";
import { askThenGo, askToMove, branchesOf, CardStayed, goesTo, handOver, letsIn, moveCard, sharedSaid, sharesOut, usersSaid, whyNot, type Mover, type Yes } from "./moving";
import { useApart } from "./apart";
import { few } from "./settings/words";
import { ChangesLine, InviteButton, ProjectActions, ProjectCrumb, ProjectMenu, ProjectNews } from "./project-header";
import { Address, askedOf, cardHref } from "../resource/address";
import { meanwhile } from "./closed";
import { cardOfAddress, Coming, ComingOver } from "../resource/coming";
import { opensPage, type CardKind, type PageCard } from "../resource/page";
import { CardSidebar } from "../resource/side";
import { canvasOf, cardOf } from "../resource/calm";
import { confirmAction } from "../confirm-dialog";
import { forgetKnown } from "@/lib/known";
import { keyTaken, offer, useOpened, type Offer } from "@/lib/opened";
import { pathOf, read, type Sent } from "../resource/secrets/read";
import { envName } from "../resource/service/words";
import { secretsSay, type SecretsSummary } from "./secrets-say";
import { tellSecrets, useToFix } from "./to-fix";
import { stagedChanges } from "./staged-changes";
import { rememberEnvs } from "@/lib/known-envs";
import { useOrgs } from "@/lib/org-scope";
import { isViewerAdmin, useViewer } from "@/lib/viewer";

// Opened from a click, never on the first paint: each brings a product's admin (roll MCP's upstream
// review and the access client, apps' project panels and domains), loaded when asked for.
// The Add panel and the project's settings load once the canvas is up and the browser idle, or on
// first opening, as the popup's sheets do (`make-sheets.ts`), so the canvas's first load is the canvas.
const Add = onDemand(() => import("./add").then((m) => m.Add));
const DeployChanges = onDemand(() => import("./deploy-changes").then((m) => m.DeployChanges));
const NewEnvironment = onDemand(() => import("./new-environment").then((m) => m.NewEnvironment));
const ShareThing = onDemand(() => import("./share-thing").then((m) => m.ShareThing));
const Promote = onDemand(() => import("./promote").then((m) => m.Promote));
const PreviewsOverlay = onDemand(() => import("./previews-overlay").then((m) => m.PreviewsOverlay));
/** What stands where no project is: whoever opens one doesn't load it. */
const MissingProject = onDemand(() => import("./missing-project").then((m) => m.MissingProject));
/** What an app may do with a bucket's files, on their line. */
const AccessOf = onDemand(() => import("../resource/link-access").then((m) => m.AccessOf));
/** The page a card opens, over the canvas: drawn ahead once it's here. */
const ResourcePages = onDemand(() => import("../resource/pages").then((m) => m.ResourcePages));
const ON_DEMAND = [Add, AccessOf, ResourcePages, MakePopup, NewServiceSheet, NewRepoSheet, NewMcpServerSheet, CiSheet, DeployChanges, NewEnvironment, Promote, ShareThing, Settings, ResourceMenu, ProjectMenu, CardMenuAt, PreviewsOverlay];

export type ProjectTab = "canvas" | "previews" | "logs" | "metrics" | "members";

type ToDoNow = typeof import("../resource/secrets/syncs").toDoNow;
/** How the Secrets page counts what's wrong; its code comes with the page's. */
const counting = () => import("../resource/secrets/syncs").then((m) => m.toDoNow);

/** The Secrets card's key on the board. */
const SECRETS = "secrets";

type Spot = { x: number; y: number };
/** The page of a server that was just made looks for it in this list, which may have been read just before. */
const madeServer = (u: Upstream) => setKnown<Upstream[]>("/v1/mcp/upstreams", (all) => [...all.filter((x) => x.id !== u.id), u], true);
const kindOf = (key: string) => key.split(":")[0] as CardKind;
/** What to press in a card's foot. */
const toPress = (says: string, go: () => void) => ({
  says,
  button: (
    <button type="button" data-main="" onClick={go}>
      {says}
    </button>
  ),
});

/** What changed, beside the canvas, and how wide the page has to be for both. */
const COLUMN = 357;
const WITH_COLUMN = 940;

/** Where the first card of an empty canvas goes. */
const FIRST = { x: 48, y: 48 };
/** The same list each time, or every click draws every card anew. */
const NOTHING_STAGED: Staged[] = [];
const NO_CARDS: ReadonlyMap<string, PageCard> = new Map();
const EVERY_KIND: ReadonlySet<ResourceKind> = new Set(RESOURCE_KINDS);
/** Where the Secrets card goes until somebody puts it somewhere: in a gap among the cards here, or beside the first one. */
const secretsBeside = (cards: readonly Card[]) => spotWithin(cards) ?? (cards.length ? spotNear([...cards], { x: cards[0].x + CARD_W + GAP_X, y: cards[0].y }) : FIRST);

/**
 * What the Secrets card shows: the project's standard environments with their counts, and what's
 * open in Health. Null while loading (`reading`), and where the caller can't read the project's secrets (or
 * this rolld doesn't run them): the canvas has no card then.
 */
function useSecretsSummary(project: string) {
  const base = pathOf(project);
  const overview = useKnown<Overview>(base, { read: () => read(base) });
  const health = useKnown<Finding[]>(`${base}/health`, { read: () => read(`${base}/health`) });
  const sent = useKnown<Sent>(`${base}/syncs`, { read: () => read(`${base}/syncs`) });
  const [toDoNow, setToDoNow] = useState<ToDoNow>();
  useEffect(() => void counting().then((count) => setToDoNow(() => count), () => {}), []);
  const envs = useMemo(() => overview.value?.environments.filter((e) => e.kind === "standard").sort((a, b) => a.position - b.position), [overview.value]);
  useEffect(() => envs && rememberEnvs(project, envs), [project, envs]);
  // Its page counts the same way, of the same answers. One that failed says nothing against them.
  const known = (h: typeof health | typeof sent) => !!h.value || !!h.error;
  const serious = toDoNow && known(health) && known(sent) ? toDoNow(health.value ?? [], sent.value ?? { syncs: [], kinds: [] }).bad.length : undefined;
  // Home and the sidebar read what Health found of every project at once, which has no sync that only fails.
  const syncs = toDoNow && serious ? Math.max(0, serious - toDoNow(health.value ?? [], { syncs: [], kinds: [] }).bad.length) : 0;
  const no = overview.error instanceof ApiError && overview.error.status === 403;
  // A server that runs none has nothing to fix there either.
  const none = no || (overview.error instanceof ApiError && overview.error.status === 404);
  useEffect(() => {
    if (none) tellSecrets(project, 0, 0, overview.at || Date.now());
    else if (serious !== undefined && health.value) tellSecrets(project, serious, syncs, health.at);
  }, [project, none, serious, syncs, health.value, health.at, overview.at]);
  const summary = useMemo((): SecretsSummary | null => (envs && serious !== undefined ? { envs, serious } : null), [envs, serious]);
  const { again } = overview, { again: checked } = health, { again: listed } = sent;
  const reload = useCallback(() => void Promise.all([again(), checked(), listed()]), [again, checked, listed]);
  useEffect(() => onSecretsChanged(reload), [reload]);
  return { summary, refused: no, reading: !summary && (!overview.error || !!envs), reload };
}

/**
 * `/dashboard/projects/$id`: the project's resources on a canvas, or (`children`, the route's
 * outlet) another of its views under the same header.
 */

export function ProjectPage({ id, tab = "canvas", children }: { id: string; tab?: ProjectTab; children?: ReactNode }) {
  const ws = useWorkspace();
  const router = useRouter();
  /** Which card's page is open, and where in it. */
  // eslint-disable-next-line react-hooks/exhaustive-deps -- a new one for each project, and for each of its tabs: it keeps the path it was made on
  const address = useMemo(() => new Address(router), [router, id, tab]);
  // The canvas stands as soon as the project is known: what its cards say comes after.
  const early = tab === "canvas" && ws.early?.id === id ? ws.early : undefined;
  const project = ws.status === "loading" ? early : ws.projects.find((p) => p.id === id);
  useEffect(() => {
    if (tab === "canvas") readEarly(id);
  }, [tab, id]);
  if (!project && ws.status === "loading") return <ProjectLoading id={id} address={address} canvas={tab === "canvas"} />;
  if (!project)
    return (
      <Suspense fallback={<AppShell crumb="Project" bleed>{null}</AppShell>}>
        <MissingProject id={id} crumb="Project" to={(id) => `/dashboard/projects/${id}`} />
      </Suspense>
    );
  return (
    <Project key={project.id} ws={ws} project={project} address={address} tab={tab}>
      {children}
    </Project>
  );
}

function Project({ ws, project, address, tab, children }: { ws: WorkspaceState; project: WorkspaceProject; address: Address; tab: ProjectTab; children?: ReactNode }) {
  const navigate = useNavigate();
  // Where it really lives, named beside it; a person may pin it to their own view.
  const orgs = useOrgs();
  const memberOf = orgs.orgs.find((o) => o.id === project.owner);
  const owningOrg = memberOf ?? project.org;
  const [selected, setSelected] = useState<string | null>(null);
  /** Opens a card: its page, or the sheet of a kind that has none yet. */
  const show = (key: string) => (opensPage(kindOf(key)) ? address.open(key) : setSelected(key));
  // What this person may see here changed: nothing they saw before is shown again.
  const role = useRef(project.role);
  useEffect(() => {
    if (role.current !== project.role) forgetKnown();
    role.current = project.role;
  }, [project.role]);
  /** The Add panel, open. Each opening is a new one. */
  const [adding, setAdding] = useState<(Adding & { n: number }) | null>(null);
  const openings = useRef(0);
  /** What's typed in the panel's box while the rest of it arrives. */
  const early = useRef<Early>({ text: "" });
  const addButton = useRef<HTMLButtonElement>(null);
  /** Where the middle of what's in view is, on the canvas (the board fills it in). */
  const hands = useRef<Hands | null>(null);
  const path = useLocation({ select: (l) => l.pathname });
  const settings = (section?: string) => openSettings(address, section);
  // `?add=service` (a tab with nothing to show yet links here) opens the Add panel; `?add=repo`
  // (Home, the list of repositories, the way back from GitHub) opens it on repositories.
  const askedAdd = useLocation({ select: (l) => (l.search as { add?: string }).add });
  /** What's being made in the popup (a staged card's comes from its selection). */
  const [asking, setAsking] = useState<Making | null>(null);
  const live = useProjectServices(project.id, ws.kinds.has("service"));
  const calls = useProjectTraffic(project.id, ws.kinds.has("service") && tab === "canvas");
  const staged = ws.staged[project.id] ?? NOTHING_STAGED;
  const changed = stagedChanges(ws, project);
  /** The changes that wait, open; `only`: asked for on that card. Kept after, so it closes as it opened. */
  const [reviewing, setReviewing] = useState<{ open: boolean; only?: string }>();
  const review = (only?: string) => {
    setNote(undefined);
    setReviewing({ open: true, only });
  };
  /** What the last thing done here did, on the canvas. */
  const [note, setNote] = useState<Note>();
  useEffect(() => {
    if (!note || note.stays) return;
    const id = setTimeout(() => setNote(undefined), 20_000);
    return () => clearTimeout(id);
  }, [note]);
  const [overlay, setOverlay] = useState(false);
  const canvas = tab === "canvas";
  /** Why this one of its pages has nothing to show, whoever kept its address. */
  const lacks = tab === "previews" ? ws.off?.has("repo") && "This roll doesn't make previews." : (tab === "logs" || tab === "metrics") && ws.off?.has("service") && "This roll doesn't run apps.";
  const narrow = useNarrow();
  /** The page's box: where a menu opened from the canvas is placed. */
  const page = useRef<HTMLDivElement>(null);
  const [wide, setWide] = useState(false);
  useEffect(() => {
    const observer = new ResizeObserver(([e]) => setWide(e.contentRect.width >= WITH_COLUMN));
    observer.observe(page.current!);
    return () => observer.disconnect();
  }, []);
  const team = useTeamOnCards(project);
  const column = canvas && wide;
  const news = inColumn(useTeamOpen()) && column;

  useEffect(() => setSelected(null), [project.id]);
  // `?card=kind:ref` (a bot's receipt, a link from outside) opens that card, once it's here: a
  // resource made a moment ago arrives on the live feed.
  const askedCard = useLocation({ select: (l) => (l.search as { card?: string }).card });
  const hasAsked = !!askedCard && project.resources.some((r) => resourceKey(r) === askedCard);
  useEffect(() => {
    if (askedCard && hasAsked && !opensPage(kindOf(askedCard))) setSelected(askedCard);
  }, [askedCard, hasAsked]);

  /** Puts the panel beside the canvas away. The address doesn't name its card any more, so its link opens it again. */
  const closeSheet = () => {
    setSelected(null);
    if (askedOf(address.get()).card) address.close();
  };

  const viewer = useViewer();
  const admin = isViewerAdmin(viewer);
  /** What each was last called, for the card of one that's gone. */
  const called = useRef(new Map<string, string>());
  // Once the canvas is known, so the card's spot is a free one.
  const ready = ws.status === "ready";
  /** Where the cards are is known before what they say: they stand there, and each says it once its product has answered. */
  const stands = ready || project.resources.length > 0;
  const coming = ws.coming ?? (ready ? undefined : EVERY_KIND);
  /** Nothing is known of this card but that it's here: what needs more isn't offered on it. */
  const silent = (key: string) => !!coming?.has(kindOf(key) as ResourceKind) && !ws.inventory.has(key);
  /** Another project shares it with this one: whose it is stays there. */
  const borrowed = (key: string) => project.resources.find((r) => resourceKey(r) === key)?.shared_from;
  /** The one of them that's asked for. The router hears of that a while later, so this asks the page's own address. */
  const asksSilent = () => project.resources.map(resourceKey).find((key) => key === address.card() && silent(key));
  const unsaid = useSyncExternalStore(address.subscribe, asksSilent, asksSilent);
  // Closed again it's here still, so its page can go back into its card.
  const wasUnsaid = useRef(unsaid);
  if (unsaid) wasUnsaid.current = unsaid;
  const unheard = project.resources.map(resourceKey).find((key) => key === wasUnsaid.current && silent(key));
  // How those stand whose product's list doesn't say: asked again when an opened one closes.
  /** What its product says of it. A repository's CI is only listed once something ran, and stands on its own before. */
  const heard = useCallback((r: { kind: ResourceKind; ref: string }) => ws.inventory.get(resourceKey(r)) ?? (r.kind === "ci" && ready && ![coming, ws.off, ws.refused, ws.unread].some((of) => of?.has("ci")) ? ciView(r.ref) : undefined), [ws.inventory, ws.off, ws.refused, ws.unread, coming, ready]);
  const looks = useLooks(useMemo(() => (tab === "canvas" && ready ? toAsk(project.resources.map(heard)) : ""), [tab, ready, project.resources, heard]), askedCard && opensPage(kindOf(askedCard)) ? askedCard : undefined);
  const resourceCards: Card[] = useMemo(() => {
    for (const [key, v] of ws.inventory) called.current.set(key, v.name);
    // In the order they were added: a card that covers an earlier one is drawn in the next free cell.
    const placed = [...project.resources].sort((a, b) => (a.added_at ?? 0) - (b.added_at ?? 0));
    const fixed = project.secrets_at ? [project.secrets_at] : [];
    const at = untangle(placed.map((r) => ({ x: r.x, y: r.y })), fixed);
    // Made and here already: that card is the one.
    const waits = (ready ? staged : NOTHING_STAGED).filter((s) => s.phase !== "creating" || !s.ref || !placed.some((r) => r.kind === s.kind && r.ref === s.ref));
    // What's still being made steps aside for what somebody else put there meanwhile.
    const taken = [...fixed, ...at];
    const aside = waits.map((s) => {
      const spot = spotNear(taken, s);
      taken.push(spot);
      return spot;
    });
    return [
      ...placed.map((r, i): Card => {
        const key = resourceKey(r);
        // Still being made, or its making failed: said on the card over what its product says.
        return { type: "placed", key, x: at[i].x, y: at[i].y, view: withProvisioning(withLook(heard(r), looks), r) ?? missing(r, { ...ws, coming }, called.current.get(key), admin), addedAt: r.added_at, from: r.shared_from && sharedSaid(r.shared_from) };
      }),
      ...waits.map((s, i): Card => ({ type: "staged", key: s.id, ...aside[i], staged: s })),
    ];
  }, [project.resources, project.secrets_at, staged, heard, ws.inventory, ws.refused, ws.unread, ws.off, coming, ready, looks, admin]);

  // The project's secrets, a card among them once it holds one, anything else is here or an address asks for them. An empty
  // project's canvas stays the list of what it could run.
  const secrets = useSecretsSummary(project.id);
  const [spot, setSpot] = useState(() => secretsSpot(project.id));
  const held = secrets.summary?.envs.reduce((n, e) => n + e.secrets, 0) ?? 0;
  const showSecrets = stands && !!secrets.summary && (held > 0 || resourceCards.length > 0 || askedCard === SECRETS);
  const secretsXY = useMemo(() => project.secrets_at ?? spot ?? secretsBeside(resourceCards), [project.secrets_at, spot, resourceCards]);
  const real: Card[] = useMemo(() => (showSecrets ? [...resourceCards, { type: "secrets", key: SECRETS, ...secretsXY }] : resourceCards), [resourceCards, showSecrets, secretsXY]);
  useWarm(ON_DEMAND, ready);
  // Nothing here yet: everything it could run, right on the canvas.
  const empty = canvas && ready && real.length === 0;
  /** What a repository on GitHub is here: its own card, else the apps that are built from it. */
  const fromGithub = useCallback(
    (repo: string) => {
      const is = (name: string | null | undefined) => name?.toLowerCase() === repo.toLowerCase();
      const own = real.flatMap((c) => (c.type === "placed" && c.view.kind === "repo" && is(c.view.github) ? [c.key] : []));
      return own.length ? own : (live.services ?? []).filter((s) => is(githubOf(s, ws.inventory))).map((s) => `service:${s.id}`);
    },
    [real, live.services, ws.inventory],
  );
  // What uses what: a service and what it links, the repository a service is deployed from, and the CI that tests it.
  const edges = useMemo(() => {
    // Another owner's repository deploys nothing here any more.
    const placed = new Set(real.filter((c) => c.type !== "placed" || !c.view.moved).map((c) => c.key));
    const all = [
      ...(live.services ?? []).flatMap((s) => (s.links ?? []).map((l) => [`service:${s.id}`, `${l.kind}:${l.ref}`] as [string, string])),
      ...(live.services ?? []).flatMap((s) => (s.source.kind === "repo" ? [[`repo:${s.source.repo}`, `service:${s.id}`] as [string, string]] : [])),
      ...project.resources.flatMap((r) => (r.kind === "ci" ? fromGithub(r.ref).map((key) => [resourceKey(r), key] as [string, string]) : [])),
      // Asked for from a service's card: joined to it before it's made.
      ...staged.flatMap((s) => (s.link ? [[`service:${s.link.service}`, s.id] as [string, string]] : [])),
    ];
    return all.filter(([a, b]) => placed.has(a) && placed.has(b));
  }, [live.services, real, staged, project.resources, fromGithub]);
  // What the services sent each other lately, on their lines (a pair with no link gets a dashed one).
  const traffic = useMemo(() => {
    if (!calls) return [];
    const envs = new Map((live.services ?? []).map((s) => [s.id, mainEnvironment(s)?.name]));
    return trafficLines(calls.edges, edges, new Set(real.map((c) => c.key)), (s) => envs.get(s), calls.seconds);
  }, [calls, edges, real, live.services]);
  /** Something is being made or started: the dots move. */
  const making = real.some((c) => (c.type === "staged" && c.staged.phase === "creating") || (c.type === "placed" && c.view.state === "starting"));
  // What somebody should see to, as the sidebar and Home count it.
  const fixes = useToFix()(project.id);
  const needs = fixes.list;
  /** The card the header asks the canvas for. */
  const [seen, setSeen] = useState<{ key: string; n: number }>();
  const current = real.find((c) => c.key === selected) ?? null;
  // What the open card is joined to (a service's databases, a database's services), for its sheet.
  const joined = useMemo(() => {
    if (!current) return [];
    const others = new Set(edges.flatMap(([a, b]) => (a === current.key ? [b] : b === current.key ? [a] : [])));
    return real.flatMap((c) => (c.type === "placed" && others.has(c.key) ? [c.view] : []));
  }, [current, edges, real]);
  /** What didn't happen, then why. It may have been refused for a right that changed, so those are asked for again. */
  const fail = (what: string) => (e: unknown) => {
    noticeFailed(what, e);
    may.again();
  };
  /**
   * Where the next card goes: beside the card it's for, where the canvas was asked, else the middle of
   * what's in view, each clear of the cards there. So what was just added is in front of whoever added it.
   */
  const next = () => {
    const of = real.find((c) => c.key === adding?.from);
    // An app stands left of what it uses, and its repository left of it.
    if (of) return spotNear(real, { x: of.x + (of.type === "placed" && !["service", "repo"].includes(of.view.kind) ? -1 : 1) * (CARD_W + GAP_X), y: of.y });
    if (adding?.at) return spotAt(real, adding.at);
    const mid = real.length ? hands.current?.middle?.() : undefined;
    return mid ? spotNear(real, { x: mid.x - CARD_W / 2, y: mid.y - CARD_H / 2 }) : real.length ? freeSpot(real) : FIRST;
  };
  /** One at a time: opening the popup, a sheet or the Add panel closes the others. */
  const only = () => {
    setAdding(null);
    setSelected(null);
    setAsking(null);
  };
  const openAdd = (how: Partial<Adding>) => {
    only();
    early.current = { text: "" };
    setAdding({ place: "middle", ...how, n: ++openings.current });
  };
  /** The keyboard goes back to where it was asked from. */
  const closeAdd = () => {
    // What was made has it already.
    const mine = !document.activeElement || document.activeElement === document.body || !!document.activeElement.closest(".ad-field");
    if (!mine) return setAdding(null);
    if (adding?.from) cardOf(adding.from)?.focus();
    else if (adding?.place === "middle") addButton.current?.focus();
    setAdding(null);
  };
  /** Makes what's staged (`id`: just that card). What isn't made says why on its card; one made but not linked is said here. */
  const create = (id?: string, making = staged.filter((s) => !id || s.id === id)) => {
    return workspace.deploy(project.id, id).then(({ made, unlinked }) => {
      // The services' links are theirs to say: read again, so the line turns solid. One may have been joined while it was being made.
      void live.refresh();
      if (unlinked.length) return showNotice({ text: unlinked.join(" "), error: true });
      for (const { id, name, kind, link } of making) {
        const ref = made.get(id);
        if (link && ref) void sayConnected(link.service, appName(link.service), [{ kind: link.kind, ref, access: link.access, name: workspaceState().inventory.get(resourceKey({ kind, ref }))?.name ?? name }]);
      }
    });
  };
  /** What an app has now, what that lets it do, and the names it's under. */
  const sayConnected = async (service: string, app: string, to: readonly { kind: ResourceKind; ref?: string; name: string; access?: FileAccess }[], undo?: () => void) => {
    const key = `service:${service}`;
    const tasks = to.find((t) => t.kind === "tasks");
    const [links, queues] = await Promise.all([
      appsApi.links(service).then((all) => all.filter((l) => to.some((t) => t.kind === l.kind && t.ref === l.ref)), () => []),
      tasks && tasksMeans(app, tasks.name),
    ]);
    const names = links.flatMap((l) => l.vars);
    // As the link says it, where it says it.
    const buckets = to.filter((t) => t.kind === "bucket").map((t) => {
      const is = links.find((l) => l.kind === "bucket" && l.ref === t.ref);
      return { ...t, prefix: is?.prefix, access: is?.access === "read" ? "read" : is?.access ? "write" : t.access } as const;
    });
    const files = (["read", "write", undefined] as const).flatMap((access) => {
      const of = buckets.filter((b) => b.access === access);
      return of.length ? [filesSaid(app, few(of.map((b) => b.name)), access)] : [];
    });
    const means = [...files, queues].filter(Boolean).join(" ") || undefined;
    const [one] = buckets;
    const widens = buckets.length === 1 && one.access === "read" && one.ref && may.on(`bucket:${one.ref}`, "admin") && may.on(key, "write");
    const widen = () =>
      void toDo(`Let ${app} add and delete files in ${one.name}`, () => appsApi.link(service, "bucket", one.ref!, one.prefix, undefined, "write")).then(() => {
        void live.refresh();
        // Undone, that's all that goes back: the app stays connected and only reads.
        const back = () => (setNote(undefined), import("../resource/link-access").then((m) => m.readAgain({ id: service, name: app }, one.ref!)).then(live.refresh, fail(`${app} can still add and delete files in ${one.name}`)));
        void sayConnected(service, app, to.map((t) => (t.kind === "bucket" ? { ...t, access: "write" } : t)), back);
      }, fail(`${app} still only reads files in ${one.name}`));
    const runs = (live.services ?? []).find((s) => s.id === service)?.environments.some((e) => e.active && may.deploys(key, e.name));
    setNote({ key, text: `${app} is connected to ${few(to.map((t) => t.name))}`, means, also: widens ? { name: "Let it add and delete too", run: widen } : undefined, names: names.length > 4 ? `${names.slice(0, 3).join(", ")} and ${names.length - 3} more` : names.join(", ") || undefined, more: runs ? { name: "Deploy to use it", run: () => review(key) } : undefined, undo });
  };
  const appName = (service: string) => (live.services ?? []).find((s) => s.id === service)?.name ?? "The app";

  const linkedTo = (service: string) => new Set((live.services ?? []).find((s) => s.id === service)?.links?.map((l) => `${l.kind}:${l.ref}`));
  /** To a bucket, a line lets the app read its files; more is asked for. A server from before has no such choice. */
  const link = (service: string, to: ResourceView, access: FileAccess | undefined = known && to.kind === "bucket" ? "read" : undefined, prefix?: string) => {
    appsApi.link(service, LINKABLE[to.kind]!, to.ref, ...(prefix || access ? ([prefix, undefined, access] as const) : [])).then(() => {
      forgetVars(service);
      live.refresh();
      void sayConnected(service, appName(service), [{ ...to, access }], () => (setNote(undefined), disconnect(service, to)));
    }, fail(`${appName(service)} isn't connected to ${to.name}`));
  };
  /** Its variables leave with the next deploy. `undo` is told what it was, which goes with it: its variables' names, and what it could do. */
  const disconnect = async (service: string, to: Pick<ResourceView, "kind" | "ref" | "name">, undo?: (was?: Link) => void) => {
    const was = undo && (await appsApi.links(service).catch(() => [])).find((l) => l.kind === LINKABLE[to.kind] && l.ref === to.ref);
    await appsApi.unlink(service, LINKABLE[to.kind]!, to.ref).then(() => {
      forgetVars(service);
      live.refresh();
      if (undo) setNote({ key: `service:${service}`, text: "Disconnected", undo: () => undo(was) });
    }, fail(`${appName(service)} is still connected to ${to.name}`));
  };
  const viewOf = (key: string) => real.flatMap((c) => (c.type === "placed" && c.key === key ? [c.view] : []))[0];
  /** The app of two cards and what it would use, where this person may connect them and they aren't yet. */
  const pairOf = (a: string, b: string, access?: FileAccess) => {
    const [from, to] = [viewOf(a), viewOf(b)];
    if (!from || !to) return;
    const [app, used] = from.kind === "service" ? [from, to] : [to, from];
    if (app.kind !== "service" || !LINKABLE[used.kind] || linkedTo(app.ref).has(resourceKey(used)) || !may.on(resourceKey(app), "write") || !may.lends(resourceKey(used), access)) return;
    return { app, used };
  };
  /** One card dropped on another: whichever of them is the app takes the other's address. */
  const join = (a: string, b: string, access?: FileAccess) => {
    const pair = pairOf(a, b, access);
    if (pair) link(pair.app.ref, pair.used, access);
  };
  // Nothing here offers what this person would be refused.
  const known = useAccessKnown(live.services);
  const may = useMay(project, known);
  /** What an app may do with the files of a bucket it's connected to, from the apps as they were read. */
  const accessOf = (app: string, bucket: string) => {
    const s = known && app.startsWith("service:") && bucket.startsWith("bucket:") ? live.services?.find((s) => `service:${s.id}` === app) : undefined;
    const access = s?.links?.find((l) => `${l.kind}:${l.ref}` === bucket)?.access;
    return s && access ? { app: s, bucket: bucket.slice(7), access } : undefined;
  };
  const { arranges, adds } = may;
  // The Secrets card's first spot is kept with the project, as any card's: it's the same for everybody, and stays when others are added.
  useEffect(() => {
    if (!showSecrets || project.secrets_at) return;
    setSpot(secretsXY);
    if (ready && may.moves) void workspace.arrange(project.id, { [SECRETS]: secretsXY }).catch(() => {});
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once, when the card first shows
  }, [showSecrets, ready, may.moves]);
  // Drawn beside its kept place, since another lies there (two made at once, or made outside the dashboard): kept where it's
  // seen, so it doesn't move by itself once the other is gone. Not at once: whoever makes it now is about to say where it goes.
  const aside = resourceCards.filter((c) => c.type === "placed" && project.resources.some((r) => resourceKey(r) === c.key && (r.x !== c.x || r.y !== c.y)));
  const asides = aside.map((c) => `${c.key} ${c.x} ${c.y}`).join();
  useEffect(() => {
    if (!ready || !asides || !may.moves) return;
    const id = setTimeout(() => void workspace.arrange(project.id, Object.fromEntries(aside.map(({ key, x, y }) => [key, { x, y }]))).catch(() => {}), 5000);
    return () => clearTimeout(id);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once for the same places
  }, [asides, ready, may.moves, project.id]);
  const drift = useProjectDrift(project, arranges ? live.services : null);
  const deploys = changed.some((c) => may.deploys(`service:${c.service}`, c.env));
  const environs = !!live.services && appsOf(live.services).some((a) => makes(a, may, ""));
  /** A new environment, being asked for. Kept after, so it closes as it opened. */
  const environment = useEnvironmentOpen();
  const [asksEnvironment, setAsksEnvironment] = useState(false);
  if (environment.open && !asksEnvironment) setAsksEnvironment(true);
  const promoted = useMemo(() => (live.services ? promotes(live.services, may) : []), [live.services, may]);
  const promote = usePromoteOpen();
  const [asksPromote, setAsksPromote] = useState(false);
  if (promote.open && !asksPromote) setAsksPromote(true);
  // Another project's, or none.
  useEffect(() => () => (closeEnvironment(), closePromote()), [project.id]);
  /** Opens the secrets, on an environment (`env`) or with the form to add one up (`add`). */
  const openSecrets = (search: Search = {}) => {
    only();
    address.open(SECRETS, search.add === "secret" ? { ...search, add: "one" } : search);
  };
  const writesSecrets = !!secrets.summary && [undefined, ...secrets.summary.envs.map((e) => e.slug)].some((env) => may.on(SECRETS, "write", env));
  const addSecret = writesSecrets ? () => openSecrets({ add: "secret" }) : undefined;
  /**
   * Off the canvas, and nothing else: it runs on, costs what it did, and is under Add. Its place offers
   * it back. The server takes nothing back that's gone, or that whoever asks can't see, so that asks first.
   */
  const takeOff = async (v: Pick<ResourceView, "ref" | "name" | "state" | "moved" | "over"> & { kind: ResourceKind }) => {
    if (v.state === "missing") {
      const means = v.moved
        ? "It belongs to another owner now, and stays as it is there."
        : v.over
          ? "It was deleted, so it can't be put back from here."
          : "It may be there without you being let in. Then it stays as it is, and you can't put its card back yourself.";
      if (await confirmAction(`Take ${v.name} off the canvas for everybody? ${means}`, { action: "Take it off", danger: false })) await workspace.unplace(project.id, v.kind, v.ref).catch(fail(`${v.name} is still on the canvas`));
      return;
    }
    const key = resourceKey(v);
    const from = borrowed(key);
    if (from) {
      const who = from.by ?? "whoever shared it";
      if (await confirmAction(`Take ${v.name} off the canvas for everybody? It's shared with ${project.name}, so nobody here can open it after that, and only ${who} can share it again. It isn't deleted.`, { action: "Take it off", danger: false })) await workspace.unplace(project.id, v.kind, v.ref).catch(fail(`${v.name} is still on the canvas`));
      return;
    }
    const users = edges.flatMap(([a, b]) => (b === key && !a.startsWith("ci:") ? (viewOf(a)?.name ?? []) : []));
    const said = users.length > 3 ? `${users.slice(0, 3).join(", ")} and ${users.length - 3} more` : users.join(users.length === 2 ? " and " : ", ");
    if (users.length && !(await confirmAction(`Take ${v.name} off the canvas? ${said} ${users.length === 1 ? "uses" : "use"} it and will go on doing so. It isn't deleted: it runs on, costs what it does now, and is under Add.`, { action: "Take off", danger: false, startsOnYes: "Undo puts it back, and it runs on" }))) return;
    const at = real.find((c) => c.key === key);
    try {
      await workspace.unplace(project.id, v.kind, v.ref);
      if (at) setNote({ gone: { x: at.x, y: at.y }, text: v.kind === "ci" ? `${v.name}'s CI is off the canvas. Its jobs go on running on roll` : `${v.name} is off the canvas and still running`, undo: () => (setNote(undefined), void workspace.place(project.id, v.kind, v.ref, at.x, at.y).catch(fail(`${v.name} is still off the canvas`))) });
    } catch (e) {
      fail(`${v.name} is still on the canvas`)(e);
    }
  };
  /** The thing being shared with another project. */
  const [sharing, setSharing] = useState<{ key: string; open: boolean }>();
  const shared = sharing && project.resources.find((r) => resourceKey(r) === sharing.key);
  const taking = useRef(takeOff);
  taking.current = takeOff;
  const products = useKnown<RoleRules>(admin ? "/v1/workspace/roles" : null).value?.products;
  /** To another project: who can open it changes, so it asks. Half of it done is said on its card, with the way to do the rest. */
  const moveAway = async (key: string, to: WorkspaceProject, said?: Yes) => {
    const [r, v] = [project.resources.find((o) => resourceKey(o) === key), viewOf(key)];
    if (!r || !v) return;
    const it: Mover = { kind: r.kind, ref: r.ref, name: v.name, under: branchesOf([...ws.inventory.values()], r.kind, r.ref) };
    let yes = said;
    try {
      if (!(await askToMove(it, project, to, { home: r.home, card: true }, (goes, now) => ((yes = now), moveCard(goes, project, to, now)), said))) return;
      setNote(undefined);
      showNotice({ text: `${v.name} is in ${to.name} now`, action: { label: `Open ${to.name}`, run: () => void navigate({ href: cardHref(to.id, key) }) } });
    } catch (e) {
      const { why, at, no } = whyNot(e);
      setNote({
        key,
        text: e instanceof CardStayed ? `${v.name} belongs to ${to.name} now, but its card is still here. ${why}` : `${v.name} didn't move to ${to.name}. ${why}`,
        more: at ? { name: `Open ${at.name}`, run: () => void navigate({ href: at.href }) } : no ? undefined : { name: e instanceof CardStayed ? "Move its card" : "Try again", run: () => void moveAway(key, to, yes) },
        stays: true,
      });
    }
    // Where each is at home now is the server's to say.
    void keepUp();
  };
  /** What's at home nowhere is only open to roll's admins, so its card is all the others see of it. */
  const letIn = async (key: string, said?: Yes) => {
    const v = viewOf(key);
    if (!v) return;
    const it: Mover = { kind: v.kind, ref: v.ref, name: v.name, under: branchesOf([...ws.inventory.values()], v.kind, v.ref) };
    const what = `Let the members of ${project.name} in`;
    let yes = said;
    try {
      const went = await askThenGo(it, project, {
        homes: true,
        ask: (_, asks) => confirmAction([`${what}? Everybody in ${project.name} gets in, by their role there. ${v.name} is this project's from then on.`, ...usersSaid(asks ?? []).flatMap((s) => ["\n", ...s])], { action: "Let them in", danger: false }),
        go: (goes, now) => ((yes = now), handOver(goes, project, now, undefined, what)),
        said,
      });
      if (!went) return;
      setNote({ key, text: `Everybody in ${project.name} can open it now, by their role` });
    } catch (e) {
      const { why, at, no } = whyNot(e);
      setNote({ key, text: `The members can't open ${v.name} yet. ${why}`, more: at ? { name: `Open ${at.name}`, run: () => void navigate({ href: at.href }) } : no ? undefined : { name: "Try again", run: () => void letIn(key, yes) }, stays: true });
    }
    void keepUp();
  };
  const remove = useCallback(({ kind, ...c }: PageCard) => void (kind !== "secrets" && taking.current({ ...c, kind })), []);
  // What a card's page starts from.
  const pageCards = useMemo(() => {
    const all = new Map(resourceCards.flatMap((c): [string, PageCard][] => (c.type === "placed" && (!coming?.has(c.view.kind) || ws.inventory.has(c.key)) ? [[c.key, { ...c.view, key: c.key, spent: ws.spend.get(c.key) }]] : [])));
    if (secrets.summary) all.set(SECRETS, { kind: SECRETS, key: SECRETS, ref: project.id, name: "Secrets", ...secretsSay(secrets.summary), meta: "", stats: [], facts: [], spent: null });
    // What the address asks for opens before the canvas knows what its card says.
    for (const key of [unheard, askedCard === SECRETS && !all.has(SECRETS) && secrets.reading ? SECRETS : undefined]) {
      const early = cardOfAddress(key, project.id);
      if (early) all.set(early.key, early);
    }
    return all;
  }, [resourceCards, ws.spend, secrets.summary, secrets.reading, project.id, askedCard, unheard, coming, ws.inventory]);
  // Add is gone once the popup it asked for is open: closed with nothing made, the keyboard goes back to where Add was asked from.
  const wayBack = useRef<{ from?: string; go: boolean }>({ go: false });
  const closeMaking = () => {
    wayBack.current.go = !!asking;
    setAsking(null);
    if (current?.type === "staged") setSelected(null);
  };
  const reveal = (key: string) => setSeen((was) => ({ key, n: (was?.n ?? 0) + 1 }));
  /** It was made, and rolld couldn't put it in the project: its card says why, and puts it here when that's pressed. */
  const outside = (kind: ResourceKind, ref: string, made: { name: string }, at: Spot) => {
    const why = outsideWhy(made);
    if (why) workspace.unplaced(project.id, kind, made.name, at, new PlaceError(ref, new Error(why)));
    return !!why;
  };
  /** Apps made here that have never run: the first time one does, its address is said. */
  const firsts = useRef(new Set<string>());
  /** An app was made: its card follows the first build as it goes, and nobody is taken off the canvas to watch one. */
  const landed = (s: Service, at: Spot, links: Service["links"] = []) => {
    if (outside("service", s.id, s, at)) return;
    firsts.current.add(s.id);
    workspace.added(project.id, serviceView(s), at.x, at.y);
    void live.refresh();
    reveal(`service:${s.id}`);
    const to = links.flatMap((l) => workspaceState().inventory.get(`${l.kind}:${l.ref}`) ?? []);
    if (to.length) void sayConnected(s.id, s.name, to.map((v) => ({ ...v, access: links.find((l) => l.kind === "bucket" && l.kind === v.kind && l.ref === v.ref)?.access === "read" ? "read" : undefined })));
  };
  useEffect(() => {
    for (const s of live.services ?? []) {
      const env = firsts.current.has(s.id) ? mainEnvironment(s) : undefined;
      if (!env?.active || !env.url) continue;
      firsts.current.delete(s.id);
      const { url } = env;
      setNote({ key: `service:${s.id}`, text: `${s.name} is live`, more: { name: "Open it", run: () => void window.open(url, "_blank", "noopener") }, close: () => setNote(undefined) });
    }
  }, [live.services]);
  const lands: Lands = {
    // Made at once: how that goes shows on its card.
    make: (kind, name, at, link, like) => {
      const s = workspace.stage(project.id, kind, name, at, link, like);
      reveal(s.id);
      void create(s.id, [s]);
    },
    app: landed,
    repo: (r) => reveal(`repo:${r.full_name}`),
    server: (u, at) => {
      madeServer(u);
      if (outside("mcp_upstream", u.id, u, at)) return;
      const view = mcpUpstream(u);
      const key = resourceKey(view);
      // rolld put its card on the canvas; this is where it was asked for.
      workspace.added(project.id, view, at.x, at.y);
      void workspace.arrange(project.id, { [key]: at }).catch(fail(`${u.name} is on the canvas, but not where you put it`));
      reveal(key);
      // Agents are offered nothing of it before that.
      setNote({ key, text: "Agents can use it once its tools are reviewed", more: { name: "Review", run: () => (opensPage("mcp_upstream") ? address.open(key) : void navigate({ href: view.href })) } });
    },
    place: (v, at) => void workspace.place(project.id, v.kind, v.ref, at.x, at.y).then(() => reveal(resourceKey(v)), fail(`${v.name} isn't on the canvas`)),
    join,
    secret: addSecret,
    askSecret: secrets.summary || secrets.refused ? () => openTeam({ what: "role" }) : undefined,
    note: (n) => {
      setNote(n);
      return () => setNote((now) => (now === n ? undefined : now));
    },
    sheet: (which, at) => {
      wayBack.current = { from: adding?.from, go: false };
      only();
      setAsking("repo" in which ? { what: "repo", at } : "ci" in which ? { what: "ci", at } : "server" in which ? { what: "mcp", at, start: which.server } : { what: "service", at, preset: which.app });
    },
  };
  // What exists opens in the side sheet; what's still to be made, in the popup.
  const sheetOpen = canvas && current?.type === "placed";
  const toMake = useMemo<Making | null>(() => {
    if (!canvas) return null;
    if (asking || current?.type !== "staged") return asking;
    const { staged } = current;
    return { what: "staged", staged, linked: staged.link && ws.inventory.get(`service:${staged.link.service}`)?.name };
  }, [canvas, asking, current, ws.inventory]);
  const popup = useKept(toMake);
  const sheet = sheetOpen ? 340 + 16 : 0;
  const covered = Math.max(sheet, news ? COLUMN : 0);

  const ci = {
    owners: memberOf ? [memberOf.name] : project.org ? [project.org.name] : [...(viewer.status === "signed_in" && viewer.handle ? [viewer.handle] : []), ...orgs.orgs.map((o) => o.name)],
    repos: new Set((live.services ?? []).flatMap((s) => githubOf(s, ws.inventory)?.toLowerCase() ?? [])),
    placed: (repo: string) => ws.projects.some((p) => p.resources.some((r) => r.kind === "ci" && r.ref.toLowerCase() === repo.toLowerCase())),
    /** Beside what it tests, where that's here. */
    add: (repo: string) => {
      const [of] = fromGithub(repo).flatMap((key) => real.find((c) => c.key === key) ?? []);
      const at = of ? spotNear(real, { x: of.x - CARD_W - GAP_X, y: of.y }) : asking?.what === "ci" ? spotNear(real, asking.at) : next();
      void workspace.place(project.id, "ci", repo, at.x, at.y).then(() => reveal(`ci:${repo}`), fail(`${repo.split("/").pop()}'s CI isn't on the canvas`));
    },
  };

  /** What stands beside the canvas is under whatever is open over it. */
  const beside: typeof openTeam = (what, from) => {
    if (asksSettings(address.get())) closeSettings(address);
    else if (askedOf(address.get()).card) address.close();
    openTeam(what, from);
  };

  // What the project can do from here, for ⌘K, the `?` list and their letters. Somebody who may only look gets what shows, not what changes.
  const opened = !!useOpened();
  const add = () => {
    if (opened) address.close();
    openAdd({});
  };
  useEffect(() => {
    if (ready && arranges && askedAdd === "ci") {
      only();
      setAsking({ what: "ci", at: next() });
    }
    if (ready && adds && (askedAdd === "service" || askedAdd === "repo")) openAdd(askedAdd === "repo" ? { scope: "repo" } : { code: true });
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once each time it's asked
  }, [askedAdd, ready]);
  // Closed, the address no longer asks for it.
  const added = useRef(false);
  const asksToAdd = !!adding || asking?.what === "ci";
  useEffect(() => {
    if (added.current && !asksToAdd && askedAdd) {
      const rest = new URLSearchParams(window.location.search);
      rest.delete("add");
      void navigate({ href: path + (rest.size ? `?${rest}` : ""), replace: true });
    }
    added.current = asksToAdd;
    // eslint-disable-next-line react-hooks/exhaustive-deps -- as it closes
  }, [asksToAdd]);
  // What's dropped anywhere on the canvas, or pasted while nobody types, is looked at by the Add panel.
  const takes = canvas && ready && adds && !opened;
  const [over, setOver] = useState(false);
  const give = useRef(openAdd);
  give.current = openAdd;
  useEffect(() => {
    if (!takes) return;
    const paste = (e: ClipboardEvent) => {
      if (keyTaken(e)) return;
      const [file] = e.clipboardData?.files ?? [];
      const text = e.clipboardData?.getData("text") ?? "";
      if (!file && !text.trim()) return;
      e.preventDefault();
      give.current(file ? { dropped: { name: "", files: [{ path: file.name, file }] } } : { pasted: text });
    };
    document.addEventListener("paste", paste);
    return () => document.removeEventListener("paste", paste);
  }, [takes]);
  const runs = !ws.off?.has("service") && project.resources.some((r) => r.kind === "service");
  const offers: (Offer | false)[] = [
    canvas && ready && adds && !empty && { id: "add", name: "Add something", also: "new app service database storage", letter: opened ? undefined : "a", run: add },
    canvas && !opened && real.length > 0 && { id: "find", name: "Find a card", also: "search", letter: "/", run: () => hands.current?.find() },
    canvas && ready && !coming?.size && !opened && !narrow && may.moves && real.length > 1 && { id: "tidy", name: "Tidy the canvas", also: "arrange order", run: () => hands.current?.tidy?.() },
    deploys && { id: "deploy", name: changed.length === 1 ? "Deploy 1 change" : `Deploy ${changed.length} changes`, run: () => review() },
    { id: "people", name: "People", also: "members roles access who", run: () => openTeam({ what: "people" }) },
    arranges && { id: "invite", name: "Invite somebody", also: "add member teammate", run: () => openTeam({ what: "people", invite: "" }) },
    { id: "changed", name: "What changed since your last visit", also: "news recent team", run: () => beside({ what: "happened" }) },
    { id: "happened", name: "Everything that happened here", also: "history activity audit log who", run: () => beside({ what: "happened", all: true }) },
    runs && { id: "deploys", name: "Who can deploy to Production", also: "rights approve protect", run: () => openTeam({ what: "deploys" }) },
    project.resources.some((r) => r.kind === "service" && may.card("service", resourceKey(r)).anywhere.manage) && { id: "stop-deploys", name: "Stop deploys to Production", also: "freeze pause block", run: () => openTeam({ what: "deploys", stop: true }) },
    environs && { id: "environment", name: "New environment", also: "staging branch copy apps add", run: () => openEnvironment() },
    promoted.length > 0 && { id: "promote", name: promoted[1]?.up ? `Promote to ${envName(promoted[0].to)}` : `Promote ${envName(promoted[0].from)} to ${envName(promoted[0].to)}`, also: "deploy release staging live", run: () => openPromote({}) },
    { id: "settings", name: "Project settings", also: "rename delete icon", run: () => settings() },
  ];
  useProjectOffers(project.name, offers.filter((o) => !!o));
  /** From a point of the screen to one of the page's box, where a menu is placed. */
  const onPage = (p: Spot) => {
    const box = page.current?.getBoundingClientRect();
    return { x: p.x - (box?.left ?? 0), y: p.y - (box?.top ?? 0) };
  };
  /** For everybody, in one write. What can't be kept goes back to where it was, and says so. */
  const moveCards = async (to: Move[]) => {
    // What isn't made yet is only in this browser.
    const own = (all: readonly Move[]) => all.forEach(({ key, x, y }) => staged.some((s) => s.id === key) && workspace.updateStaged(project.id, key, { x, y }));
    own(to);
    const here = to.filter((m) => !staged.some((s) => s.id === m.key));
    try {
      if (here.length) await workspace.arrange(project.id, Object.fromEntries([...aside, ...here].map(({ key, x, y }) => [key, { x, y }])));
      return true;
    } catch (e) {
      own(staged.flatMap((s) => (to.some((m) => m.key === s.id) ? [{ key: s.id, x: s.x, y: s.y }] : [])));
      const [{ key }] = here;
      noticeFailed(here.length > 1 ? `${here.length} cards are back where they were` : `${key === SECRETS ? "Secrets" : (viewOf(key)?.name ?? "The card")} is back where it was`, e);
      may.again();
      return false;
    }
  };
  /** Today's page of a card whose new one isn't open yet, on the part that's asked for. */
  const todays = (key: string, at: { place?: string; item?: string; env?: string } = {}) => meanwhile(project.id, { card: key, place: at.place, item: at.item, env: at.env }, ws.inventory.get(key)?.href);
  /** A card, opened: its page, or what its kind has beside the canvas until then. */
  const openCard = (key: string, more?: { env?: string; add?: boolean; place?: string; item?: string }) => {
    setNote(undefined);
    if (key === SECRETS) {
      if (more?.place) return address.open(SECRETS, { place: more.place });
      return openSecrets(more?.add ? { add: "secret" } : more?.env ? { env: more.env } : {});
    }
    only();
    const today = todays(key, more);
    if (today) void navigate({ href: today });
    else if (opensPage(kindOf(key)) && (pageCards.has(key) || silent(key))) address.open(key, more?.place || more?.env ? { place: more.place, item: more.item, env: more.env } : undefined);
    else setSelected(key);
  };
  // An app whose last deploy failed, and whose code asks for a key nobody set: its card says so, and leads there.
  const unset = useUnset(live.services, ws.inventory, askedCard);
  const apart = useApart(project.id, canvas && ready && !coming?.size && !narrow && !opened && !adding && !toMake && !making && !staged.length, real, edges, live.services, may);
  const hint: Note | undefined = apart && {
    key: resourceKey(apart.app),
    text: `${apart.app.name} isn't connected to ${apart.to.name} yet`,
    more: { name: "Connect", run: () => join(resourceKey(apart.app), resourceKey(apart.to)) },
    close: apart.close,
  };
  const opens = useRef(openCard);
  opens.current = openCard;
  const marks = useMemo(() => {
    const all = new Map<string, Marks>(team.marks);
    for (const [key, look] of looks)
      if (look && look !== "lost" && look.tone === "bad" && look.at)
        all.set(key, {
          foot: opensPage(kindOf(key)) || todays(key, look.at) ? toPress(look.many === 1 ? "See it" : "See them", () => opens.current(key, look.at)) : undefined,
          ...all.get(key),
        });
    for (const [key, look] of looks)
      if (look && look !== "lost" && look.go) {
        const { says, href } = look.go;
        all.set(key, { foot: toPress(says, () => void window.open(href, "_blank", "noopener")), ...all.get(key) });
      }
    for (const [key, names] of unset)
      all.set(key, {
        foot: may.on(key, "deploy", PRODUCTION) ? toPress(names.length === 1 ? "Set it" : "Set them", () => opens.current(key, { place: "variables" })) : undefined,
        ...all.get(key),
        line: names.length > 1 ? `${names.length} keys aren't set: ${names.join(", ")}` : `${names[0]} isn't set`,
      });
    return all;
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `looks` follows the inventory, which is all `todays` reads
  }, [team.marks, unset, looks, may]);

  return (
    <AppShell
      bleed
      crumbOnPhone
      sidebar={<CardSidebar address={address} id={project.id} project={project} cards={canvas ? pageCards : NO_CARDS} />}
      crumb={
        <>
          <ProjectCrumb project={project} org={owningOrg} settings={() => settings()} />
          <ProjectNews
            needs={canvas ? needs : []}
            counted={fixes.counted}
            see={() => {
              const at = needs.findIndex((n) => n.key === seen?.key);
              setSeen((was) => ({ key: needs[(at + 1) % needs.length].key, n: (was?.n ?? 0) + 1 }));
            }}
          >
            <ChangedSince project={project} />
            <ProjectDrift project={project.id} drift={drift} />
          </ProjectNews>
        </>
      }
      actions={
        <ProjectActions
          project={project}
          drift={drift}
          tab={tab}
          people={
            <>
              <PeopleButton project={project} />
              {arranges && <InviteButton />}
            </>
          }
          overlay={{ on: overlay, toggle: () => setOverlay((o) => !o) }}
          changes={deploys ? { count: changed.length, deploy: () => review() } : undefined}
          viewer={arranges || may.moves ? undefined : project.role}
          settings={settings}
          previews={!ws.off?.has("repo")}
          runs={runs}
          environment={environs ? () => openEnvironment() : undefined}
          add={ready && adds && !empty ? () => (adding?.place === "middle" ? closeAdd() : openAdd({})) : undefined}
          addButton={addButton}
        />
      }
    >
      <div className="absolute inset-0 flex flex-col">
        <HaltedLine project={project} />
        {deploys && <ChangesLine count={changed.length} deploy={() => review()} />}
        <div
          ref={page}
          className="relative min-h-0 flex-1 overflow-clip"
          onDragOver={(e) => {
            // A sheet with a place of its own for files takes them itself.
            const ours = takes && !e.defaultPrevented && e.dataTransfer.types.includes("Files");
            if (ours) e.preventDefault();
            if (over !== ours) setOver(ours);
          }}
          onDragLeave={(e) => !e.currentTarget.contains(e.relatedTarget as Node | null) && setOver(false)}
          onDrop={(e) => {
            setOver(false);
            if (!takes || e.defaultPrevented || !e.dataTransfer.types.includes("Files")) return;
            e.preventDefault();
            const { items } = e.dataTransfer;
            const plain = [...e.dataTransfer.files];
            const single = items.length === 1 && items[0].webkitGetAsEntry()?.isFile;
            void filesFromDrop(items).then(({ name, files }) => {
              if (files.length) openAdd({ dropped: { name: single ? "" : name, files } });
              else if (plain[0]) openAdd({ dropped: { name: "", files: [{ path: plain[0].name, file: plain[0] }] } });
            }, fail("Couldn't read what you dropped"));
          }}
        >
          {!canvas && <div className="absolute inset-0 overflow-x-hidden overflow-y-auto [scrollbar-width:thin]">{lacks ? <p className="grid h-full place-items-center px-6 text-center text-[13px] text-muted">{lacks}</p> : children}</div>}
          {canvas && !stands && <Dots />}
          {canvas && stands && (
            <Canvas
              project={project.id}
              name={project.name}
              cards={real}
              edges={edges}
              traffic={traffic}
              secrets={secrets.summary}
              spend={ws.spend}
              busy={making}
              cover={covered}
              selected={selected}
              moves={ready && may.moves}
              waits={!!coming?.size}
              removes={ready && arranges}
              connects={(key) => {
                const v = viewOf(key);
                // Everything here is connected to an app, or deployed as one.
                if (!ready || !v || silent(key) || borrowed(key) || !connects(v) || !ws.kinds.has("service")) return false;
                if (v.kind === "service") return may.on(key, "write");
                if (may.makes("service")) return v.kind === "repo" || may.lends(key);
                return v.kind !== "repo" && may.lends(key) && project.resources.some((r) => r.kind === "service" && may.on(resourceKey(r), "write"));
              }}
              joined={!!live.services}
              files={(a, b) => {
                const is = accessOf(a, b);
                return is && (
                  <Suspense fallback={<span>{is.access === "read" ? "Reads files" : "Reads, adds and deletes files"}</span>}>
                    <AccessOf {...is} project={project} may={may.on(a, "write")} changed={live.refresh} />
                  </Suspense>
                );
              }}
              open={openCard}
              clear={() => {
                setSelected(null);
                setAdding(null);
              }}
              move={moveCards}
              joins={(a, b) => !borrowed(a) && !borrowed(b) && !!pairOf(a, b)}
              link={join}
              unlink={async (a, b) => {
                const [from, to] = [viewOf(a), viewOf(b)];
                if (!from || !to) return;
                const access = accessOf(a, b)?.access === "write" ? "write" : undefined;
                if (may.lends(b, access)) void disconnect(from.ref, to, (was) => (setNote(undefined), link(from.ref, to, access, was?.prefix)));
                // There's no Undo for somebody who couldn't connect them again.
                else if (await confirmAction(`Disconnect ${from.name} from ${to.name}? Only an admin can connect them again.`, { action: "Disconnect" })) void disconnect(from.ref, to);
              }}
              connect={(key, at) => openAdd({ place: "spot", from: key, screen: onPage(at) })}
              addAt={ready && adds ? (at, screen) => openAdd({ place: "spot", at, screen: onPage(screen) }) : undefined}
              make={create}
              drop={(key) => {
                const v = viewOf(key);
                if (v) void takeOff(v);
                else workspace.unstage(project.id, key);
              }}
              menu={{
                may,
                deploy: review,
                addSecret: writesSecrets ? () => openSecrets({ add: "secret" }) : undefined,
                takeOff: (key) => {
                  const v = ready && arranges && !silent(key) ? viewOf(key) : undefined;
                  return v && (() => void takeOff(v));
                },
                goesTo: (key) => {
                  const r = project.resources.find((o) => resourceKey(o) === key);
                  return r && !silent(key) ? goesTo(project, r, ws.projects, { said: may.said, admin }) : [];
                },
                move: (key, to) => void moveAway(key, to),
                share: (key) => {
                  const r = project.resources.find((o) => resourceKey(o) === key);
                  return r && !silent(key) && sharesOut(project, r, { said: may.said }) ? { with: r.shared_to?.length ?? 0, run: () => setSharing({ key, open: true }) } : undefined;
                },
                letIn: (key) => {
                  const r = project.resources.find((o) => resourceKey(o) === key);
                  return r && !silent(key) && letsIn(project, r, { said: may.said, admin, products }) ? () => void letIn(key) : undefined;
                },
              }}
              marks={marks}
              about={team.about}
              note={note ?? hint}
              forget={() => setNote(undefined)}
              asked={seen}
              hands={hands}
            >
              {(box) =>
                overlay && (
                  <Suspense fallback={null}>
                    <PreviewsOverlay projectId={project.id} placed={project.resources} box={box} />
                  </Suspense>
                )
              }
            </Canvas>
          )}
          {canvas && stands && <Behind address={address} cards={pageCards} />}
          {column && (
            <div className="absolute inset-y-0 right-0 z-10 border-l border-line-2 bg-canvas empty:hidden" style={{ width: COLUMN }}>
              <TeamColumn project={project} />
            </div>
          )}
          {empty && !adds && (
            <div className="pointer-events-none absolute inset-0 grid place-items-center">
              <Joined project={project} adds={false}>
                <p className="text-[13px] text-muted">Nothing here yet</p>
              </Joined>
            </div>
          )}
          {canvas && (
            <Suspense fallback={<ComingOver address={address} id={project.id} project={project} />}>
              <ResourcePages address={address} project={project} cards={pageCards} services={live.services} remove={arranges ? remove : undefined} />
            </Suspense>
          )}
          {canvas && adds && (empty || adding) && (
            <Suspense fallback={<AddComing above={<Joined project={project} adds />} adding={{ ...adding, place: empty ? "inline" : adding!.place }} from={adding?.from ? viewOf(adding.from) : undefined} links={(["service", "repo", "mcp_upstream"] as const).some((k) => !ws.off?.has(k) && may.makes(k))} early={early} close={closeAdd} />}>
              <Add
                early={early}
                key={adding?.n ?? 0}
                adding={{ ...adding, place: empty ? "inline" : adding!.place }}
                ws={ws}
                project={project}
                may={may}
                services={live.services}
                envs={secrets.summary?.envs ?? []}
                spot={next}
                lands={lands}
                close={closeAdd}
              />
            </Suspense>
          )}
          {over && <div className="pointer-events-none absolute inset-2 z-40 grid place-items-center rounded-xl border-[1.5px] border-dashed border-accent text-[13px] text-accent">Drop it to add it</div>}
          <Inspector open={sheetOpen} onClose={closeSheet}>
            {current?.type === "placed" ? (
              <ResourceSheet
                key={current.key}
                view={current.view}
                spent={ws.spend.get(current.key)}
                links={joined}
                admin={may.on(current.key, "admin")}
                onOpen={(v) => {
                  setSelected(null);
                  show(resourceKey(v));
                }}
                onClose={closeSheet}
                onRemove={
                  arranges && !silent(current.key)
                    ? () => {
                        setSelected(null);
                        void takeOff(current.view);
                      }
                    : undefined
                }
              />
            ) : null}
          </Inspector>
        </div>
      </div>
      <Team project={project} beside={beside} onLeft={() => void navigate({ href: "/dashboard" }).then(loadWorkspace)} />
      {popup.value && (
        <Suspense fallback={null}>
          <MakePopup
            key={popup.key}
            project={project}
            making={popup.value}
            open={popup.open}
            onClose={closeMaking}
            onExited={popup.onExited}
            finalFocus={() => (wayBack.current.go ? ((wayBack.current.from && cardOf(wayBack.current.from)) || addButton.current) : popup.value?.what === "staged" ? cardOf(hands.current?.on() ?? "") : null)}
            onRepo={(r) => {
              // Its page, or its card selected: the clone line and where it opens are the next thing wanted.
              setAsking(null);
              show(resourceKey({ kind: "repo", ref: r.full_name }));
            }}
            onMcp={async (u, at) => {
              madeServer(u);
              // rolld put its card on the canvas; move it to the free spot, then on to its review:
              // nothing is offered to agents before one.
              const view = mcpUpstream(u);
              const key = resourceKey(view);
              workspace.added(project.id, view, at.x, at.y);
              setAsking(null);
              await workspace.arrange(project.id, { [key]: at }).catch(fail(`${u.name} is on the canvas, but not where you put it`));
              if (opensPage("mcp_upstream")) address.open(key);
              else void navigate({ href: view.href });
            }}
            onService={(s, at) => {
              setAsking(null);
              landed(s, at);
            }}
            onImported={() => {
              setAsking(null);
              live.refresh();
            }}
            ci={ci}
            onRename={(id, name) => workspace.updateStaged(project.id, id, { name })}
            onRemove={(id) => {
              setSelected(null);
              workspace.unstage(project.id, id);
            }}
            onCreate={(id) => {
              // Its card follows the making from here, and says it if it fails.
              setSelected(null);
              void create(id);
            }}
          />
        </Suspense>
      )}
      {reviewing && (
        <Suspense fallback={null}>
          <DeployChanges
            changes={changed}
            services={live.services ?? []}
            may={may}
            {...reviewing}
            onClose={() => setReviewing({ ...reviewing, open: false })}
            look={{
              app: (c) => openCard(`service:${c.service}`, { place: "deployments", env: c.env }),
              stops: () => openTeam({ what: "deploys" }),
              role: () => openTeam({ what: "role" }),
            }}
          />
        </Suspense>
      )}
      {!canvas && <TabTitle address={address} title={`${{ previews: "Previews", logs: "Logs", metrics: "Metrics", members: "Members" }[tab]} · ${project.name}`} />}
      {asksEnvironment && live.services && (
        <Suspense fallback={null}>
          <NewEnvironment
            {...environment}
            project={project}
            services={live.services}
            secrets={secrets.summary?.envs}
            may={may}
            nameOf={(key) => viewOf(key)?.name}
            onClose={closeEnvironment}
            onChanged={live.refresh}
            look={{
              app: (service, env) => openCard(`service:${service}`, { place: "deployments", env }),
              variables: (service, env) => openCard(`service:${service}`, { place: "variables", env }),
              secrets: (into, from) => address.open(SECRETS, { place: "compare", from, into }),
            }}
          />
        </Suspense>
      )}
      {sharing && shared && (
        <Suspense fallback={null}>
          <ShareThing project={project} of={shared} name={viewOf(sharing.key)?.name ?? "it"} projects={ws.projects} open={sharing.open} onClose={() => setSharing({ ...sharing, open: false })} whole={() => openTeam({ what: "people" })} />
        </Suspense>
      )}
      {asksPromote && live.services && (
        <Suspense fallback={null}>
          <Promote {...promote} project={project} services={live.services} may={may} onClose={closePromote} onChanged={live.refresh} look={(service, env, item) => openCard(`service:${service}`, { place: "deployments", env, item })} set={(service, env, item) => openCard(`service:${service}`, { place: "variables", env, item })} />
        </Suspense>
      )}
      <Meanwhile address={address} project={project.id} />
      <SettingsOver address={address} project={project} services={live.services ?? undefined} secrets={secrets.summary?.envs} may={may} />
    </AppShell>
  );
}

/** The browser's tab says which project, and which of its pages ("Previews · shop"). Its settings, over any of them, say so themselves. */
function TabTitle({ address, title }: { address: Address; title: string }) {
  useTitle(asksSettings(useSyncExternalStore(address.subscribe, address.get, address.get)) ? null : title);
  return null;
}

/** An address of a page that isn't open yet leads to today's. */
function Meanwhile({ address, project }: { address: Address; project: string }) {
  const { inventory } = useWorkspace();
  const navigate = useNavigate();
  const asked = askedOf(useSyncExternalStore(address.subscribe, address.get, address.get));
  const to = meanwhile(project, asked, inventory.get(asked.card ?? "")?.href);
  // What a link looks for stands behind its #.
  useEffect(() => void (to && navigate({ href: to + window.location.hash, replace: true })), [to, navigate]);
  return null;
}

/** While a card's page is open, nothing on the canvas under it takes the keyboard. The router hears of that a while later, so this asks the page's own address. */
function Behind({ address, cards }: { address: Address; cards: ReadonlyMap<string, PageCard> }) {
  const { card } = askedOf(useSyncExternalStore(address.subscribe, address.get, address.get));
  const open = !!card && cards.has(card) && opensPage(kindOf(card));
  useLayoutEffect(() => {
    const canvas = canvasOf();
    canvas?.toggleAttribute("inert", open);
    return () => canvas?.removeAttribute("inert");
  }, [open]);
  return null;
}

const Dots = () => <div aria-busy="true" className="absolute inset-0 bg-[radial-gradient(var(--line-3)_1px,transparent_1.3px)] [background-size:20px_20px]" />;

/** The project's frame while the workspace loads: its name's place in the header and the dot grid, so the
 *  page doesn't move when it arrives. An address that asks for a card's page has that page's frame. */
function ProjectLoading({ id, address, canvas }: { id: string; address: Address; canvas: boolean }) {
  useMarkBusy(true);
  const search = useSyncExternalStore(address.subscribe, address.get, address.get);
  const page = canvas && !!cardOfAddress(askedOf(search).card, id);
  useEffect(() => {
    if (page) ResourcePages.warm();
  }, [page]);
  return (
    <AppShell bleed sidebar={<CardSidebar address={address} id={canvas ? id : ""} />} crumb={<SkeletonCrumb />}>
      {page ? (
        <Coming address={address} id={id} />
      ) : (
        <>
          <Dots />
          <span className="sr-only" role="status">
            Loading the project
          </span>
        </>
      )}
    </AppShell>
  );
}

/** Says what the project offers. What each does is always the latest. */
function useProjectOffers(name: string, offers: Offer[]) {
  const latest = useRef(offers);
  latest.current = offers;
  const listed = JSON.stringify(offers);
  useEffect(() => {
    const all = JSON.parse(listed) as Omit<Offer, "run">[];
    return offer("project", { name, offers: all.map((o) => ({ ...o, run: () => latest.current.find((l) => l.id === o.id)?.run() })) });
  }, [name, listed]);
}

/** The repository an app is built from, as GitHub calls it. */
const githubOf = ({ github, source }: Service, inventory: ReadonlyMap<string, ResourceView>) => github?.repo ?? (source.kind === "git" ? onGithub(source.url) : source.kind === "repo" ? inventory.get(`repo:${source.repo}`)?.github : undefined);
/** Its product answered for it: it wasn't deleted, isn't switched off, and is open to this person. */
const there = (v: ResourceView) => v.state !== "missing" && v.state !== "off" && v.state !== "closed";
/**
 * What an app can do with the Tasks server it was just joined to (docs/apps/README.md, "A service's
 * Tasks key"). Nothing until roll opens Tasks to a project's people: before that it gets a full key.
 */
const tasksMeans = (app: string, server: string) =>
  workspaceApi.roles().then(
    ({ products }) => (products.includes("tasks") ? `${app} can start and stop its own work, listen to every event sent to ${server}, and take from every queue there.` : undefined),
    () => undefined,
  );
/** A card with a "+": an app (a database for it), what an app links (an app for it), a repository (the app that deploys it). */
const connects = (v: ResourceView) => there(v) && (v.kind === "repo" || !!LINKABLE[v.kind]);
