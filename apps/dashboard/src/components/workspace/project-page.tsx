import { Bot, Eye, KeyRound, Plus, Settings } from "lucide-react";
import { useTitle } from "@/lib/use-title";
import { useLocation, useNavigate } from "@tanstack/react-router";
import { Suspense, useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { secretsApi } from "@/lib/secrets-api";
import { toFix } from "@/lib/secrets-health";
import type { Search } from "@/lib/search";
import type { ResourceKind, WorkspaceProject } from "@/lib/workspace-api";
import { CARD_H, CARD_W, CREATABLE, freeSpot, GAP_X, KIND_BLURB, KIND_LABEL, mcpUpstream, missing, resourceKey, service as serviceView, spotAt, spotNear, suggestName, trafficLines, untangle, withProvisioning, type ResourceView } from "@/lib/workspace-resources";
import { saveSecretsSpot, secretsSpot, type SecretsSpot } from "@/lib/workspace-secrets-card";
import { manages } from "@/lib/workspace-members";
import { useWorkspace, workspace, type WorkspaceState } from "@/lib/workspace-store";
import { useProjectServices, useProjectTraffic } from "../apps/live";
import { mainEnvironment } from "@/lib/apps-services";
import { appsApi, type Service } from "@/lib/apps-api";
import { FolderDeploy } from "../apps/folder-deploy";
import { ProjectDrift } from "../apps/project-drift";
import { LINKABLE } from "@/lib/linkable";
import { AppShell } from "../app-shell";
import { SkeletonCrumb, SkeletonList } from "../loading";
import { onDemand, useWarm } from "../on-demand";
import { useMarkBusy } from "../mark-state";
import { Board, type Card } from "./board";
import { useNarrow } from "@/lib/use-narrow";
import { GhostCard, ResourceCard, SecretsCard, StagedCard, type SecretsSummary } from "./cards";
import { KindTile } from "./kind";
import { Inspector, ResourceMenu, ResourceSheet, SheetLoading, StagedSheet } from "./inspector";
import { ProjectAgents, threadsOf, useAgents } from "./agents";
import { AddList } from "./add-list";
import { ConnectList } from "./connect-list";
import { Dock } from "./dock";
import { ProjectIcon } from "./project-icon";
import { ProjectTabs } from "./project-tabs";
import { MissingProject } from "./missing-project";
import { DeployChanges, stagedChanges } from "./deploy-changes";
import { PreviewsOverlay } from "./previews-overlay";
import { rememberEnvs } from "@/lib/known-envs";
import { useFollowScope, useOrgs } from "@/lib/org-scope";
import { inOwnView, useShortcuts } from "@/lib/shortcuts";
import { LivesIn, PinButton } from "./shortcuts";

// Opened from a click, never on the first paint: each brings a product's admin (roll MCP's upstream
// review and the access client, apps' project panels and domains), loaded when asked for.
// The Add menu's sheets and project settings: New service brings apps' builds and imports (and four
// products' clients for an import's links), a repository the picker and code hosting, settings
// apps' domains. They load once the canvas is up and the browser idle, or on first opening (under
// a `SheetLoading` of their own head), so the canvas's first load is the canvas.
const NewServiceSheet = onDemand(() => import("../apps/new-service").then((m) => m.NewServiceSheet));
const NewRepoSheet = onDemand(() => import("./new-repo").then((m) => m.NewRepoSheet));
const NewMcpServerSheet = onDemand(() => import("./new-mcp-server").then((m) => m.NewMcpServerSheet));
const ProjectSettings = onDemand(() => import("./project-settings").then((m) => m.ProjectSettings));
const ON_DEMAND = [NewServiceSheet, NewRepoSheet, NewMcpServerSheet, ProjectSettings, ResourceMenu];

const btn =
  "flex h-7 items-center gap-1.5 rounded-md border border-line-2 bg-raised px-2.5 text-[12px] font-medium inset-shadow-highlight transition-colors hover:border-line-3";

export type ProjectTab = "canvas" | "previews" | "logs" | "metrics" | "members";

/** The secrets editor: most of a page's code, loaded when its card is first opened. */
const SecretsCanvasPanel = onDemand(() => import("../secrets/canvas-panel").then((m) => m.SecretsCanvasPanel));

/** The Secrets card's key on the board. */
const SECRETS = "secrets";

type Spot = { x: number; y: number };

/**
 * The empty canvas's sketch: what a project usually is, as cards that aren't made yet, on the
 * grid's own cells (so the first real card lands where its sketch was). Code on the left, the
 * service that runs it, and what the service reads on the right.
 */
const SKETCH = {
  repo: { x: 48, y: 134 },
  service: { x: 352, y: 134 },
  data: { x: 656, y: 48 },
  secrets: { x: 656, y: 220 },
} as const;
/** The sketch's middle, and where its foot (the full list, a folder to drop) starts. */
const SKETCH_MID = (SKETCH.repo.x + SKETCH.data.x + CARD_W) / 2;
const SKETCH_FOOT = SKETCH.secrets.y + CARD_H + 36;
const GHOST = "ghost:";

/**
 * What the Secrets card shows: the project's standard environments with their counts, and what's
 * open in Health. Null while loading, and where the caller can't read the project's secrets (or
 * this rolld doesn't run them): the canvas has no card then.
 */
function useSecretsSummary(project: string) {
  const [summary, setSummary] = useState<SecretsSummary | null>(null);
  const [tick, setTick] = useState(0);
  useEffect(() => {
    let live = true;
    const api = secretsApi(project);
    Promise.all([api.overview(), api.health().catch(() => [])]).then(
      ([o, h]) => {
        if (!live) return;
        const envs = o.environments.filter((e) => e.kind === "standard").sort((a, b) => a.position - b.position);
        rememberEnvs(project, envs);
        setSummary({ envs, serious: toFix(h).length });
      },
      () => live && setSummary(null),
    );
    return () => {
      live = false;
    };
  }, [project, tick]);
  return { summary, reload: useCallback(() => setTick((n) => n + 1), []) };
}

/**
 * `/dashboard/projects/$id`: the project's resources on a canvas, or (`children`, the route's
 * outlet) another of its views under the same header.
 */

export function ProjectPage({ id, tab = "canvas", children }: { id: string; tab?: ProjectTab; children?: ReactNode }) {
  const ws = useWorkspace();
  const project = ws.projects.find((p) => p.id === id);
  if (!project && ws.status === "loading") return <ProjectLoading />;
  if (!project) return <MissingProject crumb="Project" to={(id) => `/dashboard/projects/${id}`} />;
  return (
    <Project key={project.id} ws={ws} project={project} tab={tab}>
      {children}
    </Project>
  );
}

function Project({ ws, project, tab, children }: { ws: WorkspaceState; project: WorkspaceProject; tab: ProjectTab; children?: ReactNode }) {
  const navigate = useNavigate();
  // An org's project is that org's context: the sidebar follows it there, and back on one of yours.
  // One the person shows in their own view opens there: they stay where they manage everything.
  const kept = useShortcuts();
  useFollowScope(project.owner || null, kept.status === "loading" ? null : inOwnView(project, kept.list));
  // Where it really lives, named beside it; a person may pin it to their own view.
  const orgs = useOrgs();
  const owningOrg = project.owner?.startsWith("org_") ? orgs.orgs.find((o) => o.id === project.owner) : undefined;
  // The tab says which project, and which of its pages ("Previews · shop").
  useTitle(tab === "canvas" ? project.name : `${{ previews: "Previews", logs: "Logs", metrics: "Metrics", members: "Members" }[tab]} · ${project.name}`);
  const [selected, setSelected] = useState<string | null>(null);
  /** The Add list, open: over the dock's button, or (`screen`) where the canvas was right-clicked, for a card `at` that spot. */
  const [adding, setAdding] = useState<{ at?: Spot; screen?: Spot } | null>(null);
  // Escape in the Add menu gives the keyboard back to the button that opened it.
  const addButton = useRef<HTMLButtonElement>(null);
  /** A card's "+", open: what goes with that card, at the button. */
  const [connecting, setConnecting] = useState<{ key: string; screen: Spot } | null>(null);
  /** Where the middle of what's in view is, on the canvas (the board fills it in). */
  const centre = useRef<(() => Spot) | null>(null);
  const [error, setError] = useState<string | null>(null);
  // `?settings=services` (a service's Settings links here) opens the project's settings there;
  // `?settings=general` (⌘K) at its first tab. Closing drops it, so the same link opens it again.
  const asked = useLocation({ select: (l) => (l.search as { settings?: string }).settings });
  const path = useLocation({ select: (l) => l.pathname });
  const [settings, setSettings] = useState(asked === "services" || asked === "general");
  useEffect(() => {
    if (asked === "services" || asked === "general") setSettings(true);
  }, [asked]);
  const closeSettings = () => {
    setSettings(false);
    if (asked) void navigate({ href: path, replace: true });
  };
  // Mounted from its first opening on (it's lazy), so it animates closed like any dialog.
  const [settingsSeen, setSettingsSeen] = useState(settings);
  useEffect(() => {
    if (settings) setSettingsSeen(true);
  }, [settings]);
  // `?add=service` (a tab with nothing to show yet links here) opens the Add menu; `?add=repo`
  // (Home, the list of repositories) opens the repository sheet.
  const askedAdd = useLocation({ select: (l) => (l.search as { add?: string }).add });
  useEffect(() => {
    if (askedAdd === "service") setAdding({});
  }, [askedAdd]);
  /** Where a new service's card goes while its sheet is open; `preset`: what it was asked for with, from a card. */
  const [newService, setNewService] = useState<(Spot & { preset?: { repo?: string; links?: string[] } }) | null>(null);
  /** Where a new MCP server's card goes while its sheet is open (only its admins register one). */
  const [newMcp, setNewMcp] = useState<Spot | null>(null);
  /** Where a repository's card goes while its sheet is open. */
  const [newRepo, setNewRepo] = useState<Spot | null>(null);
  const live = useProjectServices(project.id, ws.kinds.has("service"));
  const calls = useProjectTraffic(project.id, ws.kinds.has("service") && tab === "canvas");
  const staged = ws.staged[project.id] ?? [];
  const busy = staged.some((s) => s.phase === "creating");
  // Services whose environments changed since their live deployment: staged too (Railway's).
  const changed = stagedChanges(ws, project);
  const [reviewing, setReviewing] = useState(false);
  const pending = staged.length + changed.length;
  const repos = useMemo(() => new Set(project.resources.filter((r) => r.kind === "repo").map((r) => r.ref)), [project.resources]);
  // Open while the project has a repository its agents can work in; the toggle decides after that.
  const [agentsOpen, setAgentsOpen] = useState(repos.size > 0);
  // Closed until asked for below 1024 px: on a phone it covers the page, and on a tablet beside the
  // sidebar it left the page about 230 px (a previews row and the members' table were cut).
  useEffect(() => {
    if (!window.matchMedia("(min-width: 1024px)").matches) setAgentsOpen(false);
  }, []);
  const [overlay, setOverlay] = useState(false);
  const canvas = tab === "canvas";
  const narrow = useNarrow();
  /** The page's box: where a menu opened from the canvas is placed. */
  const page = useRef<HTMLDivElement>(null);

  useEffect(() => setSelected(null), [project.id]);
  // `?card=kind:ref` (a bot's receipt, a link from outside) opens that card, once it's here: a
  // resource made a moment ago arrives on the live feed.
  const askedCard = useLocation({ select: (l) => (l.search as { card?: string }).card });
  const hasAsked = !!askedCard && project.resources.some((r) => resourceKey(r) === askedCard);
  useEffect(() => {
    if (askedCard && hasAsked) setSelected(askedCard);
  }, [askedCard, hasAsked]);

  const resourceCards: Card[] = useMemo(() => {
    // In the order they were added: a card that covers an earlier one is drawn in the next free cell.
    const placed = [...project.resources].sort((a, b) => (a.added_at ?? 0) - (b.added_at ?? 0));
    const at = untangle(placed.map((r) => ({ x: r.x, y: r.y })));
    return [
      ...placed.map((r, i): Card => {
        const key = resourceKey(r);
        // Still being made, or its making failed: said on the card over what its product says.
        return { type: "placed", key, x: at[i].x, y: at[i].y, view: withProvisioning(ws.inventory.get(key), r) ?? missing(r, ws.refused, ws.unread), addedAt: r.added_at };
      }),
      ...staged.map((s): Card => ({ type: "staged", key: s.id, x: s.x, y: s.y, staged: s })),
    ];
  }, [project.resources, staged, ws.inventory, ws.refused, ws.unread, ws.status]);

  // The project's secrets, a card among them: once it holds one, once anything else is here, or
  // once it was put here. An empty project's canvas stays the list of what it could run.
  const secrets = useSecretsSummary(project.id);
  const [spot, setSpot] = useState<SecretsSpot | null>(() => secretsSpot(project.id));
  /** What the secrets panel opens on (an environment, the add form or the paste dialog); `n` makes each opening a new one. */
  const [secretsAt, setSecretsAt] = useState<{ search: Search; n: number }>({ search: {}, n: 0 });
  const held = secrets.summary?.envs.reduce((n, e) => n + e.secrets, 0) ?? 0;
  const showSecrets = !!secrets.summary && (held > 0 || resourceCards.length > 0 || !!spot?.pinned);
  // Where its sketch was on the empty canvas, or the nearest clear spot under that.
  const secretsXY = useMemo(() => (spot ? { x: spot.x, y: spot.y } : spotAt(resourceCards, SKETCH.secrets)), [spot, resourceCards]);
  const placeSecrets = (next: SecretsSpot) => {
    setSpot(next);
    saveSecretsSpot(project.id, next);
  };
  // Its first spot is kept, so the card doesn't move when another takes the one beside it.
  useEffect(() => {
    if (showSecrets && !spot) placeSecrets({ ...secretsXY });
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once, when the card first shows
  }, [showSecrets]);
  const real: Card[] = useMemo(() => (showSecrets ? [...resourceCards, { type: "secrets", key: SECRETS, ...secretsXY }] : resourceCards), [resourceCards, showSecrets, secretsXY]);
  // Once the canvas is known, so the card's spot is a free one.
  const ready = ws.status === "ready";
  useWarm(ON_DEMAND, ready);
  // Nothing here yet: the canvas sketches a start (a phone, whose canvas is a list, gets the list).
  const empty = canvas && ready && real.length === 0;
  const canSecret = !!secrets.summary;
  const ghosts = useMemo(() => {
    if (!empty || narrow) return [];
    const data = CREATABLE.find((k) => k !== "service" && ws.kinds.has(k));
    return [
      ws.kinds.has("repo") && { key: "repo", ...SKETCH.repo, label: `Add a ${KIND_LABEL.repo.toLowerCase()}` },
      ws.kinds.has("service") && { key: "service", ...SKETCH.service, label: `Add a ${KIND_LABEL.service.toLowerCase()}` },
      data && { key: data, ...SKETCH.data, label: `Add ${KIND_LABEL[data]}` },
      canSecret && { key: "secrets", ...SKETCH.secrets, label: "Add a secret" },
    ]
      .filter((g) => !!g)
      .map((g): Card => ({ type: "ghost", ...g, key: GHOST + g.key }));
  }, [empty, narrow, ws.kinds, canSecret]);
  const cards = real.length ? real : ghosts;

  // A service and the databases it links, joined on the canvas (Railway's lines); the sketch's
  // cards, joined as they would be.
  const edges = useMemo(() => {
    const placed = new Set(cards.map((c) => c.key));
    const lines = ghosts.length
      ? ([
          [`${GHOST}repo`, `${GHOST}service`],
          ...ghosts.filter((g) => g.x === SKETCH.data.x).map((g): [string, string] => [`${GHOST}service`, g.key]),
        ] as [string, string][])
      : [
          ...(live.services ?? []).flatMap((s) => (s.links ?? []).map((l) => [`service:${s.id}`, `${l.kind}:${l.ref}`] as [string, string])),
          // Asked for from a service's card: joined to it before it's made.
          ...staged.flatMap((s) => (s.link ? [[`service:${s.link.service}`, s.id] as [string, string]] : [])),
        ];
    return lines.filter(([a, b]) => placed.has(a) && placed.has(b));
  }, [live.services, cards, ghosts, staged]);
  // What the services sent each other lately, on their lines (a pair with no link gets a dashed one).
  const traffic = useMemo(() => {
    if (!calls || ghosts.length) return [];
    const envs = new Map((live.services ?? []).map((s) => [s.id, mainEnvironment(s)?.name]));
    return trafficLines(calls.edges, edges, new Set(cards.map((c) => c.key)), (s) => envs.get(s), calls.seconds);
  }, [calls, edges, cards, ghosts.length, live.services]);
  /** What's being made or started: its lines carry a dot, and the field sweeps. */
  const making = useMemo(
    () => new Set(cards.filter((c) => (c.type === "staged" && c.staged.phase === "creating") || (c.type === "placed" && c.view.state === "starting")).map((c) => c.key)),
    [cards],
  );
  const current = real.find((c) => c.key === selected) ?? null;
  // What the open card is joined to (a service's databases, a database's services), for its sheet.
  const joined = useMemo(() => {
    if (!current) return [];
    const others = new Set(edges.flatMap(([a, b]) => (a === current.key ? [b] : b === current.key ? [a] : [])));
    return real.flatMap((c) => (c.type === "placed" && others.has(c.key) ? [c.view] : []));
  }, [current, edges, real]);
  useEffect(() => {
    if (askedAdd === "repo" && ready) setNewRepo(freeSpot(real));
    // eslint-disable-next-line react-hooks/exhaustive-deps -- asked once, not again as cards move
  }, [askedAdd, ready]);

  const fail = (e: unknown) => setError(e instanceof Error ? e.message : String(e));
  /**
   * Where the next card goes: `at` (a sketch's own spot), where the canvas was asked (clear of the
   * cards there), else the middle of what's in view (clear of the cards there too), so what was
   * just added is in front of whoever added it.
   */
  const next = (at?: Spot) => {
    if (at) return at;
    if (adding?.at) return spotAt(real, adding.at);
    const mid = centre.current?.();
    return mid ? spotNear(real, { x: mid.x - CARD_W / 2, y: mid.y - CARD_H / 2 }) : freeSpot(real);
  };
  /** One sheet at a time: opening one closes the lists and the others. */
  const only = () => {
    setAdding(null);
    setConnecting(null);
    setSelected(null);
    setNewService(null);
    setNewMcp(null);
    setNewRepo(null);
  };
  const stage = (kind: ResourceKind, spot?: Spot) => {
    const at = next(spot);
    if (kind === "service") {
      // A service needs a source before it can be anything: its own sheet, made at once.
      only();
      setNewService(at);
      return;
    }
    const taken = new Set([...ws.inventory.values()].map((v) => v.name).concat(staged.map((s) => s.name)));
    const s = workspace.stage(project.id, kind, suggestName(kind, project.name, taken), at);
    only();
    setSelected(s.id);
  };
  /** Makes what's staged (`id`: just that card). One made but not linked is said, not lost. */
  const create = (id?: string) => {
    const linked = staged.some((s) => s.link && (!id || s.id === id));
    void workspace.deploy(project.id, id).then((unlinked) => {
      // The services' links are theirs to say: read again, so the line turns solid.
      if (linked) void live.refresh();
      if (unlinked.length) setError(unlinked.join(" "));
    }, fail);
  };

  // A card's "+": what it could be joined to, and what's made new beside it.
  const of = connecting ? real.find((c) => c.key === connecting.key) : undefined;
  const plus = of?.type === "placed" ? of : undefined;
  // Next to it, in the grid the cards keep; the nearest clear spot when that one's taken.
  const beside = (c: Card, side: 1 | -1) => spotNear(real, { x: c.x + side * (CARD_W + GAP_X), y: c.y });
  const linkedTo = (service: string) => new Set((live.services ?? []).find((s) => s.id === service)?.links?.map((l) => `${l.kind}:${l.ref}`));
  const link = (service: string, to: ResourceView) => {
    setConnecting(null);
    appsApi.link(service, LINKABLE[to.kind]!, to.ref).then(() => live.refresh(), fail);
  };
  const newLinked = (kind: ResourceKind) => {
    if (!plus) return;
    const taken = new Set([...ws.inventory.values()].map((v) => v.name).concat(staged.map((s) => s.name)));
    const s = workspace.stage(project.id, kind, suggestName(kind, project.name, taken), beside(plus, 1), { service: plus.view.ref, kind: LINKABLE[kind]! });
    only();
    setSelected(s.id);
  };
  const newServiceFor = () => {
    if (!plus) return;
    const repo = plus.view.kind === "repo";
    const at = beside(plus, repo ? 1 : -1);
    only();
    setNewService({ ...at, preset: repo ? { repo: plus.view.ref } : { links: [plus.key] } });
  };
  // Who arranges the canvas (places, moves, removes; adds): the project's admins and owners, and
  // the operator. A viewer or developer reads it (roll-auth's roles), so nothing here offers a write.
  const arranges = manages(project.role);
  const addMcp = manages(project.role)
    ? () => {
        const at = next();
        only();
        setNewMcp(at);
      }
    : undefined;
  const addRepo = (spot?: Spot) => {
    const at = next(spot);
    only();
    setNewRepo(at);
  };
  const attach = (v: ResourceView) => {
    const at = next();
    setAdding(null);
    workspace.place(project.id, v.kind, v.ref, at.x, at.y).then(() => setSelected(resourceKey(v)), fail);
  };
  /** Opens the secrets editor on the canvas: on an environment, or with its add form or paste dialog up. */
  const openSecrets = (search: Search = {}) => {
    only();
    setSecretsAt((s) => ({ search, n: s.n + 1 }));
    setSelected(SECRETS);
  };
  const addSecret = secrets.summary
    ? (how: "secret" | "paste", at?: Spot) => {
        // Asked for, so it's on the canvas from now on: where it was asked, if it wasn't there yet.
        if (!spot?.pinned) placeSecrets({ ...(showSecrets ? secretsXY : next(at)), pinned: true });
        openSecrets({ add: how });
      }
    : undefined;
  const deploy = () => {
    setSelected(null);
    // Redeploys are read before they're fired: what changed in each, in one sheet.
    if (changed.length) setReviewing(true);
    else create();
  };
  const closeSheets = () => {
    setSelected(null);
    setNewService(null);
    setNewMcp(null);
    setNewRepo(null);
  };
  const secretsOpen = canvas && current?.type === "secrets";
  /**
   * A service was made: it stays on the canvas, open. Its card follows the first build as it goes
   * (queued, building, live, or failed), and its sheet leads to the log; nobody is taken off the
   * canvas to watch a build.
   */
  const landed = (s: Service, at: Spot) => {
    workspace.added(project.id, serviceView(s), at.x, at.y);
    live.refresh();
    setSelected(resourceKey({ kind: "service", ref: s.id }));
  };
  const sheetOpen = canvas && (!!current || !!newService || !!newMcp || !!newRepo);
  const covered = sheetOpen ? (secretsOpen ? 760 : !!newService && !current ? 460 : 340) + 16 : 0;

  // `a` opens Add (not while typing, nor over a dialog or a menu).
  useEffect(() => {
    if (!canvas) return;
    const key = (e: KeyboardEvent) => {
      const t = e.target as HTMLElement | null;
      if (e.key !== "a" || e.metaKey || e.ctrlKey || e.altKey || e.defaultPrevented || t?.closest?.("input, textarea, select, [contenteditable], [role=dialog], [role=menu]")) return;
      e.preventDefault();
      setConnecting(null);
      setAdding({});
    };
    document.addEventListener("keydown", key);
    return () => document.removeEventListener("keydown", key);
  }, [canvas]);
  // New service picks from a list, then fills a short form: it gets more room than a summary.
  const roomy = !!newService && !current;
  /** A sketched card, clicked: the real one is made (or its sheet opens) where the sketch was. */
  const pick = (ghost: Card) => {
    const at = { x: ghost.x, y: ghost.y };
    const what = ghost.key.slice(GHOST.length);
    if (what === "repo") addRepo(at);
    else if (what === "secrets") addSecret?.("secret", at);
    else stage(what as ResourceKind, at);
  };

  return (
    <AppShell
      bleed
      crumbOnPhone
      crumb={
        <button onClick={() => setSettings(true)} className="min-h-6 flex min-w-0 items-center gap-2 rounded-md py-0.5 pr-1.5 pl-0.5 transition-colors hover:bg-fg/[0.05]" title="Project settings">
          {owningOrg && (
            <span className="flex shrink-0 items-center gap-1.5 text-muted">
              <LivesIn org={owningOrg} />
              <span aria-hidden className="text-line-3">/</span>
            </span>
          )}
          <ProjectIcon project={project} className="size-5" />
          <span title={project.name} className="truncate">{project.name}</span>
          {project.description && <span title={project.description} className="truncate font-normal text-subtle max-lg:hidden">{project.description}</span>}
        </button>
      }
      actions={
        <>
          {pending > 0 && (
            <span className="flex items-center gap-2 border-r border-line pr-2 text-[12px] text-muted">
              <span className="rounded border border-accent/40 px-1.5 font-mono text-[10.5px] text-accent">{pending}</span>
              <span className="max-md:hidden">{pending === 1 ? "staged change" : "staged changes"}</span>
              {staged.length > 0 && (
                <button disabled={busy} onClick={() => workspace.unstage(project.id)} className="rounded px-1.5 py-1 hover:bg-fg/[0.05] hover:text-fg disabled:opacity-50">
                  Discard
                </button>
              )}
              <button
                disabled={busy}
                onClick={deploy}
                className="h-7 rounded-md bg-fg px-2.5 text-[12px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-50"
              >
                {busy ? "Creating…" : changed.length ? "Review and deploy" : staged.length > 1 ? `Create ${staged.length}` : "Create"}
              </button>
            </span>
          )}
          <ProjectTabs project={project.id} current={tab} />
          {canvas && (
            <button
              className={`grid size-7 place-items-center rounded-md transition-colors ${overlay ? "bg-fg/[0.07] text-fg" : "text-muted hover:bg-fg/[0.05] hover:text-fg"}`}
              onClick={() => setOverlay((o) => !o)}
              aria-pressed={overlay}
              aria-label="Show previews on the canvas"
              title="Show each preview's branches beside their parents"
            >
              <Eye className="size-4" />
            </button>
          )}
          <ProjectDrift project={project} services={live.services} />
          <button className={`${btn} ${agentsOpen ? "border-line-3 bg-fg/[0.06]" : ""}`} onClick={() => setAgentsOpen((o) => !o)} aria-pressed={agentsOpen} title="This project's agents">
            <Bot className="size-3.5" />
            <span className="max-md:hidden">Agents</span>
            <AgentsWorking repos={repos} />
          </button>
          {owningOrg && <PinButton kind="project" refId={project.id} compact />}
          <button onClick={() => setSettings(true)} aria-label="Project settings" title="Project settings" className="grid size-7 place-items-center rounded-md text-muted hover:bg-fg/[0.05] hover:text-fg">
            <Settings className="size-4" />
          </button>
        </>
      }
    >
      <div ref={page} className="absolute inset-0 overflow-clip">
        {!canvas && (
          <div className={`absolute inset-y-0 right-0 left-0 transition-[left] duration-300 ease-drawer motion-reduce:transition-none ${agentsOpen ? "md:left-[272px]" : ""}`}>
            {children}
          </div>
        )}
        {canvas && <Board
          shift={agentsOpen ? 272 : 0}
          cover={covered}
          centre={centre}
          foot={64}
          cards={cards}
          edges={edges}
          traffic={traffic}
          busy={making}
          extent={ghosts.length ? { x0: SKETCH.repo.x, y0: -72, x1: SKETCH.data.x + CARD_W, y1: SKETCH_FOOT + (ws.kinds.has("service") ? 150 : 32) } : undefined}
          selected={selected}
          onSelect={(k) => {
            const ghost = k?.startsWith(GHOST) ? ghosts.find((g) => g.key === k) : undefined;
            if (ghost) return pick(ghost);
            // Its editor keeps where it is when its card is clicked again.
            if (k === SECRETS) return void (selected !== SECRETS && openSecrets());
            setSelected(k);
            if (k) {
              setNewService(null);
              setNewMcp(null);
              setNewRepo(null);
            }
            setAdding(null);
            setConnecting(null);
          }}
          locked={!arranges}
          onMove={(c, x, y) => {
            if (!arranges) return;
            if (c.type === "secrets") placeSecrets({ x, y, pinned: true });
            else if (c.type === "staged") workspace.updateStaged(project.id, c.key, { x, y });
            else if (c.type === "placed") workspace.place(project.id, c.view.kind, c.view.ref, x, y).catch(fail);
          }}
          onAddAt={!arranges ? undefined : (at, screen) => {
            closeSheets();
            setConnecting(null);
            setAdding({ at, screen });
          }}
          render={(c, on) =>
            c.type === "placed" ? (
              <>
                <ResourceCard view={c.view} spent={ws.spend.get(c.key)} selected={on} />
                {connects(c.view) && !narrow && (
                  // The card's port: what goes with it, made or joined from here.
                  <button
                    type="button"
                    aria-label={`Connect ${c.view.name}`}
                    aria-expanded={connecting?.key === c.key}
                    title={c.view.kind === "service" ? `Give ${c.view.name} a database` : c.view.kind === "repo" ? `Deploy ${c.view.name}` : `Use ${c.view.name} from a service`}
                    onClick={(e) => {
                      const box = page.current?.getBoundingClientRect();
                      const from = e.currentTarget.getBoundingClientRect();
                      setAdding(null);
                      setConnecting((was) => (was?.key === c.key ? null : { key: c.key, screen: { x: from.right - (box?.left ?? 0) + 8, y: from.top - (box?.top ?? 0) - 8 } }));
                    }}
                    className={`absolute top-1/2 -right-3 grid size-6 -translate-y-1/2 place-items-center rounded-full border bg-sheet shadow-card transition-[opacity,scale,color,border-color] duration-150 hover:scale-110 hover:border-accent/60 hover:text-accent focus-visible:opacity-100 motion-reduce:transition-none ${
                      on || connecting?.key === c.key ? "border-accent/60 text-accent opacity-100" : "border-line-3 text-muted opacity-0 group-hover:opacity-100"
                    }`}
                  >
                    <Plus className="size-3.5" />
                  </button>
                )}
              </>
            ) : c.type === "staged" ? (
              <StagedCard staged={c.staged} onCreate={() => create(c.key)} />
            ) : c.type === "ghost" ? (
              <Ghost what={c.key.slice(GHOST.length)} />
            ) : (
              <SecretsCard summary={secrets.summary!} selected={on} onOpen={(env) => openSecrets(env ? { env } : {})} onAdd={() => openSecrets({ add: "secret" })} />
            )
          }
        >
          {overlay && <PreviewsOverlay projectId={project.id} placed={project.resources} />}
          {ghosts.length > 0 && (
            <Sketch
              away={sheetOpen}
              name={project.name}
              drop={
                ws.kinds.has("service") ? (
                  <FolderDeploy
                    compact
                    env="production"
                    make={(name) => appsApi.create({ project: project.id, name, source: { kind: "upload" }, ...SKETCH.service })}
                    onDeployed={(_, s) => {
                      if (!s) return;
                      landed(s, SKETCH.service);
                    }}
                  />
                ) : null
              }
            />
          )}
        </Board>}
        {empty && narrow && (
          <Empty
            ws={ws}
            project={project}
            onNew={stage}
            onAttach={attach}
            onRepo={addRepo}
            onMcp={addMcp}
            onSecret={addSecret}
            drop={
              ws.kinds.has("service") ? (
                <FolderDeploy
                  compact
                  env="production"
                  make={(name) => appsApi.create({ project: project.id, name, source: { kind: "upload" }, x: 48, y: 48 })}
                  onDeployed={(_, s) => {
                    if (!s) return;
                    landed(s, { x: 48, y: 48 });
                  }}
                />
              ) : null
            }
          />
        )}
        <ProjectAgents open={agentsOpen} repos={repos} onClose={() => setAgentsOpen(false)} />
        {(() => {
          const list = <AddList key={adding?.screen ? `${adding.screen.x}:${adding.screen.y}` : "dock"} ws={ws} project={project} open={canvas && !!adding} onNew={stage} onAttach={attach} onRepo={addRepo} onMcp={addMcp} onSecret={addSecret} />;
          const close = () => {
            // Opened from the canvas, it has no button to hand the keyboard back to.
            if (!adding?.screen) addButton.current?.focus();
            setAdding(null);
          };
          return (
            <>
              <Pop open={canvas && !!adding?.screen} at={adding?.screen} onClose={close}>
                {list}
              </Pop>
              {canvas && !arranges && (
                <p className="pointer-events-none absolute right-6 bottom-4 z-10 max-w-[calc(100%-3rem)] rounded-full border border-line-2 bg-panel/90 px-3 py-1.5 text-[12px] text-muted">
                  View only: your role here is {project.role}. Its admins arrange the canvas.
                </p>
              )}
              {canvas && arranges && (
                <Dock
                  left={(agentsOpen && !narrow ? 272 : 0) + (narrow ? 12 : 176)}
                  right={narrow ? 12 : Math.max(176, covered)}
                  kinds={QUICK.filter((k) => ws.kinds.has(k))}
                  open={!!adding && !adding.screen}
                  add={addButton}
                  onAdd={() => {
                    setConnecting(null);
                    setAdding((a) => (a && !a.screen ? null : {}));
                  }}
                  onKind={(k) => stage(k)}
                  onSecret={addSecret ? () => addSecret("secret") : undefined}
                >
                  <Pop open={!!adding && !adding.screen} onClose={close}>
                    {list}
                  </Pop>
                </Dock>
              )}
            </>
          );
        })()}
        <Pop open={canvas && !!plus} at={connecting?.screen} onClose={() => setConnecting(null)} width={280}>
          {plus && (
            <ConnectList
              key={plus.key}
              view={plus.view}
              linkable={real.flatMap((c) => (c.type === "placed" && c.view.kind !== "service" && LINKABLE[c.view.kind] && c.view.state !== "missing" && !linkedTo(plus.view.ref).has(c.key) ? [c.view] : []))}
              makeable={CREATABLE.filter((k) => k !== "service" && ws.kinds.has(k) && LINKABLE[k])}
              services={(live.services ?? []).filter((s) => !s.links?.some((l) => `${l.kind}:${l.ref}` === plus.key))}
              onLink={link}
              onNew={newLinked}
              onNewService={newServiceFor}
            />
          )}
        </Pop>
        {error && (
          <button
            onClick={() => setError(null)}
            className="rise absolute bottom-3 left-1/2 z-30 -translate-x-1/2 rounded-lg border border-danger/40 bg-sheet px-3 py-1.5 text-[12px] text-danger shadow-pop"
          >
            {error}
          </button>
        )}
        <Inspector open={sheetOpen} wide={secretsOpen} roomy={roomy} hug={!!current && !secretsOpen} onClose={closeSheets}>
          {newRepo && !current ? (
            <Suspense fallback={<SheetLoading kind="repo" title="Add a repository" sub={<>The code {project.name} is built from</>} onClose={() => setNewRepo(null)} />}>
            <NewRepoSheet
              project={project}
              spot={newRepo}
              onClose={() => setNewRepo(null)}
              onAdded={(r) => {
                // Its card, selected: the clone line and where it opens are the next thing wanted.
                setNewRepo(null);
                setSelected(resourceKey({ kind: "repo", ref: r.full_name }));
              }}
            />
            </Suspense>
          ) : newMcp && !current ? (
            <Suspense fallback={<SheetLoading kind="mcp_upstream" title="Add an MCP server" sub="Its tools, for this project's agents" onClose={() => setNewMcp(null)} />}>
            <NewMcpServerSheet
              key={`mcp:${newMcp.x}:${newMcp.y}`}
              project={project}
              onClose={() => setNewMcp(null)}
              onMade={async (u) => {
                // rolld put its card on the canvas; move it to the free spot, then on to its review:
                // nothing is offered to agents before one.
                workspace.added(project.id, mcpUpstream(u), newMcp.x, newMcp.y);
                setNewMcp(null);
                await workspace.place(project.id, "mcp_upstream", u.id, newMcp.x, newMcp.y).catch(fail);
                void navigate({ href: mcpUpstream(u).href });
              }}
            />
            </Suspense>
          ) : newService && !current ? (
            <Suspense fallback={<SheetLoading kind="service" title="New service" sub="Where is the code?" onClose={() => setNewService(null)} />}>
            <NewServiceSheet
              key={JSON.stringify(newService.preset ?? null)}
              project={project}
              spot={newService}
              preset={newService.preset}
              onClose={() => setNewService(null)}
              onImported={() => {
                setNewService(null);
                live.refresh();
              }}
              onCreated={(s) => {
                landed(s, newService);
                setNewService(null);
              }}
            />
            </Suspense>
          ) : current?.type === "placed" ? (
            <ResourceSheet
              key={current.key}
              view={current.view}
              spent={ws.spend.get(current.key)}
              links={joined}
              onOpen={(v) => setSelected(resourceKey(v))}
              onClose={() => setSelected(null)}
              onRemove={
                arranges
                  ? () => {
                      setSelected(null);
                      workspace.unplace(project.id, current.view.kind, current.view.ref).catch(fail);
                    }
                  : undefined
              }
            />
          ) : current?.type === "staged" ? (
            <StagedSheet
              key={current.key}
              staged={current.staged}
              linked={current.staged.link ? ws.inventory.get(`service:${current.staged.link.service}`)?.name : undefined}
              onClose={() => setSelected(null)}
              onRename={(name) => workspace.updateStaged(project.id, current.key, { name })}
              onRemove={() => {
                setSelected(null);
                workspace.unstage(project.id, current.key);
              }}
              onDeploy={() => create(current.key)}
            />
          ) : secretsOpen ? (
            <Suspense fallback={<div aria-busy="true" className="skeleton-in p-4"><SkeletonList rows={5} tile={false} /></div>}>
              <SecretsCanvasPanel key={secretsAt.n} project={project} initial={secretsAt.search} onClose={() => setSelected(null)} onWrite={secrets.reload} />
            </Suspense>
          ) : null}
        </Inspector>
      </div>
      <DeployChanges ws={ws} project={project} open={reviewing} onClose={() => setReviewing(false)} />
      {/* Loaded once it's first opened (it brings apps' panels and domains), kept after so it closes as it opens. */}
      {settingsSeen && (
        <Suspense fallback={null}>
          <ProjectSettings project={project} open={settings} initialTab={asked === "services" ? "apps" : "general"} onClose={closeSettings} />
        </Suspense>
      )}
    </AppShell>
  );
}

/** The project's frame while the workspace loads: its name's place in the header and the dot grid, so the
 *  page doesn't move when it arrives. */
function ProjectLoading() {
  useMarkBusy(true);
  return (
    <AppShell
      bleed
      crumb={<SkeletonCrumb />}
    >
      <div aria-busy="true" className="absolute inset-0 bg-[radial-gradient(var(--line-3)_1px,transparent_1.3px)] [background-size:20px_20px]">
        <span className="sr-only" role="status">
          Loading the project
        </span>
      </div>
    </AppShell>
  );
}

/** A sketched card's face: what it would be, and what a click on it starts. */
function Ghost({ what }: { what: string }) {
  if (what === "secrets")
    return (
      <GhostCard
        tile={
          <span className="grid size-7 shrink-0 place-items-center rounded-md border border-line-2 bg-raised text-fg inset-shadow-highlight">
            <KeyRound className="size-3.5" />
          </span>
        }
        name="Secrets"
        sub="variables and secrets"
        hint="One value per environment, sealed"
      />
    );
  const kind = what as ResourceKind;
  const hint = kind === "service" ? "A repository, an image or a folder" : kind === "repo" ? "Agents work here, checks run here" : "Made when you deploy";
  return <GhostCard tile={<KindTile kind={kind} size={28} />} name={KIND_LABEL[kind]} sub={KIND_BLURB[kind]} hint={hint} idle={kind !== "repo"} />;
}

/**
 * What an empty canvas says around its sketched cards, drawn on the canvas with them (it pans and
 * zooms as they do): the question over them, and under them the way to everything else (the whole
 * list, as a menu) and a folder dropped to deploy it.
 */
function Sketch({ name, drop, away }: { name: string; drop?: ReactNode; /** A sheet is open over it: its words step aside (half of a headline under a panel reads as a mistake). */ away: boolean }) {
  const fade = `transition-opacity duration-200 ease-out-soft motion-reduce:transition-none ${away ? "pointer-events-none opacity-0" : "opacity-100"}`;
  return (
    <>
      <div className={`rise pointer-events-none absolute w-[640px] -translate-x-1/2 text-center ${fade}`} style={{ left: SKETCH_MID, top: -48 }} aria-hidden={away}>
        <h2 className="text-[20px] font-semibold tracking-[-0.045em]">What should {name} run?</h2>
        <p className="mt-1.5 text-[12.5px] text-muted">Pick a card to make it there, or Add anything else from the bar below. Everything scales to zero when it&apos;s idle.</p>
      </div>
      {drop && (
        <div className={`rise absolute w-[440px] -translate-x-1/2 ${fade}`} style={{ left: SKETCH_MID, top: SKETCH_FOOT }} inert={away}>
          {drop}
        </div>
      )}
    </>
  );
}

/**
 * An empty project on a phone: what it could run, as one list (Railway's "What can we help with?"): deploy your
 * code, a database or storage, its secrets and variables, or something already made. Then a folder
 * dropped anywhere on that list's foot deploys it.
 */
function Empty({
  ws,
  project,
  onNew,
  onAttach,
  onRepo,
  onMcp,
  onSecret,
  drop,
}: {
  ws: WorkspaceState;
  project: WorkspaceProject;
  onNew: (k: ResourceKind) => void;
  onAttach: (v: ResourceView) => void;
  onRepo: () => void;
  onMcp?: () => void;
  onSecret?: (how: "secret" | "paste") => void;
  drop?: ReactNode;
}) {
  return (
    <div className="pointer-events-none absolute inset-0 overflow-y-auto p-4">
      <div className="rise pointer-events-auto mx-auto flex min-h-full w-full max-w-[440px] flex-col justify-center py-6">
        <h2 className="text-center text-[18px] font-semibold tracking-[-0.045em]">What should {project.name} run?</h2>
        <p className="mt-1 text-center text-[12.5px] text-muted">Everything in a project scales to zero when it&apos;s idle.</p>
        <div className="mt-5 overflow-hidden rounded-xl border border-line-2 bg-sheet shadow-card inset-shadow-highlight">
          <AddList ws={ws} project={project} inline onNew={onNew} onAttach={onAttach} onRepo={onRepo} onMcp={onMcp} onSecret={onSecret} />
        </div>
        {drop && <div className="mt-3">{drop}</div>}
      </div>
    </div>
  );
}

const MENU_W = 310;
const MENU_H = 420;

/**
 * A menu on the page: where the canvas was asked (`at`, within the page's box, kept whole on it),
 * or in its parent's flow (over the dock). It stays mounted to fade out.
 */
function Pop({ open, at, width = MENU_W, onClose, children }: { open: boolean; at?: Spot; width?: number; onClose: () => void; children: ReactNode }) {
  const el = useRef<HTMLDivElement>(null);
  // Kept while it fades out, so a menu closing doesn't jump back to the corner.
  const last = useRef(at);
  if (open) last.current = at;
  const spot = last.current;
  // Whole on the page: a right-click near an edge opens it back from there.
  const box = el.current?.parentElement;
  const left = spot ? Math.max(8, Math.min(spot.x, (box?.clientWidth ?? Infinity) - width - 8)) : undefined;
  const top = spot ? Math.max(8, Math.min(spot.y, (box?.clientHeight ?? Infinity) - MENU_H - 8)) : undefined;
  return (
    // Closed, it stays mounted to fade out, but out of the Tab order and the screen reader's view.
    <div
      ref={el}
      aria-hidden={!open}
      inert={!open}
      style={spot ? { left, top, width } : { width }}
      className={`z-30 overflow-hidden rounded-xl border border-line-2 bg-popover shadow-pop inset-shadow-highlight transition-[opacity,scale] duration-150 ease-out-soft motion-reduce:transition-none ${spot ? "absolute origin-top-left" : "origin-bottom"} ${
        open ? "pointer-events-auto scale-100 opacity-100" : "pointer-events-none scale-95 opacity-0"
      }`}
      onKeyDown={(e) => e.key === "Escape" && (e.stopPropagation(), onClose())}
    >
      {children}
    </div>
  );
}

/** One click each in the dock; the rest are in its list. */
const QUICK: ResourceKind[] = ["service", "postgres", "redis", "bucket"];

/** A card with a "+": a service (a database for it), what a service links (a service for it), a repository (the service that deploys it). */
const connects = (v: ResourceView) => v.state !== "missing" && (v.kind === "repo" || !!LINKABLE[v.kind]);

/** The Agents button's dot while any of the project's agents works. Its own component: the agents'
 *  state changes with every event they send, and only this dot shows it, not the whole canvas. */
function AgentsWorking({ repos }: { repos: Set<string> }) {
  const agents = useAgents();
  const working = agents ? threadsOf(agents, repos).filter((t) => t.status !== "idle").length : 0;
  return working > 0 ? <span className="pulse-dot size-1.5 rounded-full bg-accent" aria-label={`${working} working`} /> : null;
}
