import { HorizonMark, useReducedMotion } from "@roll/brand";
import { AnimatePresence, motion, useIsPresent } from "motion/react";
import { Archive, ArrowLeft, ChevronDown, ChevronUp, MoreHorizontal, Pin, PinOff, Plus, RotateCw, Search, Server, Settings, Share2, X, Zap } from "lucide-react";
import { createPortal } from "react-dom";
import { memo, useCallback, useContext, useDeferredValue, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { ShellMenu } from "../shell-context";
import { Link } from "@/components/link";
import { isBusy, reachable, type Request, type Thread } from "@/lib/agents-api";
import { POP_IN, POP_OUT } from "@/lib/agents-motion";
import { setActiveClient, type AgentsClient } from "@/lib/agents-client";
import { absorbChildren, deriveGraph, FOLDED_MACHINES, foldCommands, foldMachines, foldQuiet, groupByStatus, newestRuns, sameGraph, SHOWN_IN_GROUP, SHOWN_THREADS, type Graph, type GraphNode } from "@/lib/agents-graph";
import { rolling } from "@/lib/agents-rolling";
import { emptyData, runsOf, waitingOnYou, type AgentsData } from "@/lib/agents-store";
import { FLEET, FLEET_STAYS, type Direction, type Size } from "@/lib/agents-layout";
import { closePalette, noteThreadOpen, openPalette, togglePalette } from "@/lib/agents-palette";
import { useSayHere } from "@/lib/use-here";
import { useKeyboard } from "@/lib/keyboard-inset";
import { lastInputWasKeyboard } from "@/lib/input-modality";
import type { AgentsServices } from "@/lib/agents-services";
import { hideAgents, isNewAgentKey, newAgentHint, closeAgentsView, isPage, openedFromPage, SPACE, setAgentsView, threadOfView, useAgentsSurface, type AgentsView, type AutomationsView, type SpacePage } from "@/lib/agents-surface";
import { isBuilder } from "@/lib/automations-nav";
import { ALL, applyDisplay, applyView, byMachine, deleteView, directionOf, focusOn, isEmptyFilter, isPinned, keepProject, machineCards, pinKey, pinnedConversations, pinOf, projectOf, viewStorageKey, withDirection, type Pin as PinRec, type StatusFilter } from "@/lib/agents-views";
import { desktop, onDesktopDeepLink, useDesktop } from "@/lib/desktop";
import { LINK_PARAMS, type IntegrationsLink } from "@/lib/integrations-api";
import { useModelPrefsSync, useOwnerSettings } from "@/lib/owner-settings";
import { useTitle } from "@/lib/use-title";
import { useMarkState, useMarkStateValue } from "../mark-state";
import { SignIn, TokenButton } from "../code/sign-in";
import { btn } from "../ui";
import { CenterNote, Trouble } from "./center-note";
import { AddMachineDialog, type Way as AddWay } from "./add-machine";
import { AccessNode, AccessProvider, AddMenu, useAccess } from "./access";
import { withAccess } from "@/lib/agents-access";
import { AgentsCanvas, type CanvasHandle, type CanvasLink } from "./agents-canvas";
import { AutomationsSheet } from "./automations/sheet";
import { Notices, useUnseenNotices } from "./automations/notices";
import { CommandPalette, type PaletteHost } from "./command-palette";
import { openIntegrations } from "./integrations";
import { Menu } from "./menu";
import { Launcher } from "./new-agent";
import { useKept } from "./ui/dialog";
import { AgentsLayer } from "./ui/layer";
import { PinnedConversation, PinnedDiff, PinnedTerminal } from "./pinned";
import { changeTone } from "./change";
import { insideRows, MachineNode, ProjectNode, RequestNode, SubagentNode, THREAD_H, ThreadCard, useThreadFacts, type InsideRow, type ThreadFacts } from "./nodes";
import { CanvasProjectsProvider, type CanvasProjects } from "./machine-projects";
import { CanvasFoldsProvider, type CanvasFolds } from "./canvas-folds";
import { FoldedMachines } from "./folded-machines";
import { FoldedThreads, StatusHeader } from "./folded-threads";
import type { StatusGroup } from "@/lib/agents-graph";
import { ProjectDialogs } from "./project-actions";
import { PromptBar } from "./prompt-bar";
import { RightDock } from "./right-dock";
import { PendingRequest } from "./pending-request";
import { SettingsPanel } from "./settings-panel";
import { useSandboxes } from "./sandbox";
import { Conversation, IconButton } from "./session";
import { closeTopLayer } from "./escape-layers";
import { openSettings } from "./provider-setup";
import { useFocusRescue } from "./focus-rescue";
import { showCommand } from "./commands";
import { CloseTerminal, FoldTerminal, showTerminal, TerminalNode } from "./terminal";
import { threadDone } from "./thread-status";
import { saySpace } from "@/lib/agents-space";
import { MachineLists } from "./space-lists";
import { pageTitle, PlaceBar, placeOf, up, usePlace } from "./space-place";
import { SidebarToggle, ThreadsSidebar, useSidebarOpen } from "./threads-sidebar";
import { whereWords } from "./where";
import { AgentsContext, useAgents, useAgentsSnapshot, useHold, useMarkDriver, type AgentsCtx } from "./use-agents";
import { useSession } from "@/lib/accounts-session";
import { Here } from "../desks/here";
import { useAgentsConnection } from "./use-connection";
import { apiHost, STUCK_MS } from "@/lib/agents-load";
import { ADD_MACHINE_EVENT } from "./settings-ui";
import { OwnerSwitcher } from "./owner-switcher";
import { NoOwner } from "./no-owner";
import { PinButtons, pinEntries, PinTools, useCanvasViews, ViewsBar, type CanvasViews } from "./views";
import { ThreadMenuHost } from "./thread-menu";
import { GatewayPopupHost } from "./gateway/popup";
import { GatewayMeHost } from "./gateway/me-host";
import { BulkBar, SelectionHost, useBulk, type Bulk } from "./bulk-bar";
import { ThreadCollection, useCollection } from "./thread-list";
import { needsMe, nextOf, rowsOf } from "@/lib/agents-collection";
import { selection } from "@/lib/agents-selection";
import { botsInView, layoutOf, type SandboxBots } from "@/lib/agents-views";
import { useSandboxBots } from "./sandbox-bot";
import { agentsSurface } from "@/lib/agents-surface";
import { showInboxToast } from "./threads-sidebar";
import { useSignInTerminals } from "./sign-in";

const loadMe = () => import("./gateway/me");

/** Threads whose detail the canvas follows besides the open one, so their subagents show. */
const MAX_FOLLOWED_BUSY = 12;

const PHONE = "(max-width: 640px)";

/** For a store that never changes (the platform). */
const noSubscribe = () => () => {};

let phoneQuery: { of: typeof window.matchMedia; mq: MediaQueryList } | null = null;
// One query list: a snapshot is read on every render of every card (`matchMedia` per render showed in profiles).
const phoneMq = () => {
  if (phoneQuery?.of !== window.matchMedia) phoneQuery = { of: window.matchMedia, mq: window.matchMedia(PHONE) };
  return phoneQuery.mq;
};
/** A phone-sized screen. */
export function usePhone(): boolean {
  return useSyncExternalStore(
    (fn) => {
      const mq = phoneMq();
      mq.addEventListener("change", fn);
      return () => mq.removeEventListener("change", fn);
    },
    () => phoneMq().matches,
    () => false,
  );
}

/** The dashboard page and the desktop app's dedicated Agents window. */
export function AgentsPage({
  demo = false,
  owner,
  wait = false,
  focus,
  integrations,
  standalone = false,
}: {
  demo?: boolean;
  owner?: string;
  /** It isn't known yet whose the space's are. */
  wait?: boolean;
  focus?: string;
  integrations?: IntegrationsLink | null;
  standalone?: boolean;
}) {
  const { client, services, error, need, admin, retry } = useAgentsConnection({ owner, demo, wait });
  const session = useSession();
  const all = admin || (!!owner && session.status === "signed_in" && !!session.user.admin);
  useLayoutEffect(() => {
    if (!integrations) return;
    openIntegrations(integrations);
    const url = new URL(window.location.href);
    for (const k of LINK_PARAMS) url.searchParams.delete(k);
    window.history.replaceState(window.history.state, "", url);
  }, [integrations]);
  const menu = useContext(ShellMenu);
  const mac = standalone && desktop()?.platform === "darwin";
  return (
    <div className={`relative isolate ${standalone ? "h-dvh" : "h-full"} bg-bg text-fg`} data-agents data-desktop={mac ? "agents-mac" : undefined}>
      {client && services ? (
        <AgentsSurface client={client} services={services} demo={demo} admin={all} chrome={standalone ? "window" : "dashboard"} onClose={standalone ? undefined : hideAgents} focus={focus} />
      ) : (
        <>
          {!standalone && (
            <div className="absolute inset-x-2 top-2 z-10 flex items-center">
              {menu}
              <span className="ml-auto md:hidden">
                <IconButton label="Close" onClick={hideAgents}><X className="size-4" /></IconButton>
              </span>
            </div>
          )}
          <CenterNote shimmer={!error} action={need === "owner" ? <NoOwner /> : need === "pick" ? <OwnerSwitcher owner="" /> : retry ? <Trouble onRetry={retry} /> : error ? <SignIn /> : undefined}>
            {error ?? "Connecting…"}
          </CenterNote>
        </>
      )}
    </div>
  );
}

// In their own module, so the header can show them without loading the canvas (agents-control.tsx).
export { CenterNote, Trouble } from "./center-note";

/**
 * The owner's agents until their first state is in: "Loading…", then, if it fails or hasn't come in
 * STUCK_MS, what it's waiting on and what to do (not an empty canvas with its "Add a machine" tile, as
 * if there were no machines).
 */
function FirstLoad({ client, error, status, failed }: { client: AgentsClient; error: string | null; status?: number; failed: boolean }) {
  const [attempt, setAttempt] = useState(0);
  const [late, setLate] = useState(false);
  useEffect(() => {
    setLate(false);
    const t = setTimeout(() => setLate(true), STUCK_MS);
    return () => clearTimeout(t);
  }, [attempt]);
  if (!failed && !late) return <CenterNote shimmer>Loading {client.owner}&apos;s agents…</CenterNote>;
  const retry = () => {
    client.retry();
    setAttempt((n) => n + 1);
  };
  const text = !failed
    ? `Still waiting for ${client.owner}'s agents from roll's API at ${apiHost()}. The network may be down, or the server.`
    : status === 401 || status === 403
      ? `roll didn't let the saved token see ${client.owner}'s agents (${status}): it may have been revoked, or be for another owner.`
      : status == null
        ? `Can't reach roll's API at ${apiHost()}${error ? ` (${error})` : ""}. It tries again by itself.`
        : `Couldn't load ${client.owner}'s agents: ${error}`;
  return (
    <CenterNote action={<Trouble onRetry={retry} />}>
      {text}
    </CenterNote>
  );
}

/**
 * The agents: the canvas of everything, one conversation, or a new agent's composer, as the store
 * says (`lib/agents-surface.ts`). Escape on the canvas returns to the previous dashboard page.
 */
export function AgentsSurface({
  client,
  services,
  demo,
  chrome,
  onClose,
  focus: initialFocus,
  admin: signedInAsAdmin = false,
}: {
  client: AgentsClient;
  services: AgentsServices;
  demo: boolean;
  chrome: "dashboard" | "window";
  onClose?: () => void;
  /** A canvas node to show first (`m:…`, `x:…`). */
  focus?: string;
  /** Signed in as admin: the header switches between owners. */
  admin?: boolean;
}) {
  useHold(client);
  useEffect(() => {
    setActiveClient(client);
    return () => setActiveClient(null);
  }, [client]);
  const snap = useAgentsSnapshot(client)!;
  const data = snap.data;
  const menu = useContext(ShellMenu);
  const phone = usePhone();
  const sandboxes = useSandboxes(services, client.owner, data);
  const admin = signedInAsAdmin && !demo;
  const { view, page } = useAgentsSurface();
  const [adding, setAdding] = useState<false | AddWay | "any">(false);
  const [showArchived, setShowArchived] = useState(false);
  const [sidebar, setSidebar] = useSidebarOpen(phone);
  const canvas = useRef<CanvasHandle>(null);
  // The prompt bar's dock: the canvas keeps cards clear of it.
  const dock = useRef<HTMLDivElement>(null);
  // And the canvas's zoom bar: the prompt bar keeps clear of that.
  const [zoomBar, setZoomBar] = useState<HTMLDivElement | null>(null);
  // The page is the canvas with only what it's about (`usePlace`).
  const place = usePlace(client, page, data);
  const onlyMachine = page.kind === "machines" ? page.machine : undefined;
  const focused = page.kind === "project" ? page.project : null;
  const views = useCanvasViews(services.canvas, client.owner, data.canvas?.revision ?? 0, place);
  const root = useRef<HTMLDivElement | null>(null);
  useFocusRescue(root);
  // The same element as state: the launcher portals into it.
  const [rootEl, setRootEl] = useState<HTMLDivElement | null>(null);
  const attachRoot = useCallback((el: HTMLDivElement | null) => {
    root.current = el;
    setRootEl(el);
  }, []);
  const pendingFocus = useRef<string | null>(initialFocus ?? null);

  const threadOpen = view.kind === "thread" ? data.threads.get(view.thread) : undefined;
  // A conversation that's gone (deleted, or never loaded here) falls back to the canvas.
  const gone = useGone(view.kind === "thread" ? view.thread : null, !!threadOpen, snap.conn === "live");
  useEffect(() => {
    if (gone) closeAgentsView();
  }, [gone]);
  const shown: AgentsView = gone ? page : view;
  // In the dashboard the sidebar has the places and the lists; the page keeps one quiet line of its own.
  const dashboard = chrome === "dashboard";
  const quiet = dashboard && !phone;
  // The tab says what's open, and a bot asked beside it is told (`lib/use-here.ts`).
  const where = dashboard && snap.loaded !== false && (isPage(shown) || threadOpen) ? whereWords(data, page, threadOpen?.value.id) : null;
  useTitle(where && (threadOpen || page.kind !== "canvas") ? `${where.name} · ${SPACE}` : null);
  useSayHere(where?.name ?? null, where?.what);
  // The launcher chooses its project and draft once. A direct link can arrive before the first snapshot.
  const launcher = useKept(shown.kind === "new" && snap.loaded !== false && shown);
  const addMachine = useKept(adding);
  // The card beside the open panel, selected on the canvas (a conversation opened from a run, in the automations sheet, too).
  const selected =
    shown.kind === "thread" ? `t:${shown.thread}` : shown.kind === "automations" && shown.thread ? `t:${shown.thread}` : shown.kind === "settings" && shown.target !== "owner" ? shown.target : undefined;
  // The automations sheet: what it highlights on the canvas (a run's threads), Back for Escape,
  // the builder maximized, and the sheet kept a beat after it closes so it can slide out.
  const [highlighted, setHighlighted] = useState<readonly string[]>([]);
  const runInSheet = useRef<{ view: AutomationsView; keys: readonly string[] } | null>(null);
  const sheetBack = useRef<(() => void) | null>(null);
  const [maximized, setMaximized] = useMaximized();
  const wide = !phone && maximized && shown.kind === "automations" && isBuilder(shown);
  const firstHighlight = highlighted[0];
  useEffect(() => {
    runInSheet.current = shown.kind === "automations" && shown.run && highlighted.length ? { view: shown, keys: highlighted } : null;
  }, [shown, highlighted]);
  useEffect(() => {
    if (!firstHighlight || selected) return;
    const t = setTimeout(() => canvas.current?.reveal(firstHighlight), 280);
    return () => clearTimeout(t);
  }, [firstHighlight, selected]);
  useEffect(() => {
    if (!selected) return;
    // Once the panel has made the canvas narrower.
    const t = setTimeout(() => canvas.current?.reveal(selected), 280);
    return () => clearTimeout(t);
  }, [selected]);

  // Detail for the open conversation, and for busy threads so their subagents appear.
  useEffect(() => {
    const want = new Set<string>();
    // A conversation opened over a run in the sheet too (it stayed "Loading the conversation…").
    const open = threadOfView(shown);
    if (open) want.add(open);
    let busy = 0;
    for (const r of data.threads.values()) {
      if (isBusy(r.value.status) && busy < MAX_FOLLOWED_BUSY) {
        want.add(r.value.id);
        busy++;
      }
    }
    client.follow("surface", want);
  }, [client, data.threads, shown]);
  useEffect(() => () => client.unfollow("surface"), [client]);

  // A run in the automations sheet and the cards it highlights: one of those cards opens its
  // conversation in the sheet, over the run (Back returns to it), not in place of the sheet.
  const openThread = useCallback((thread: string) => {
    // How often and how lately, for the command palette's ranking.
    noteThreadOpen(thread);
    const inSheet = runInSheet.current;
    if (inSheet?.keys.includes(`t:${thread}`)) setAgentsView({ ...inSheet.view, thread });
    else setAgentsView({ kind: "thread", thread });
  }, []);
  const close = closeAgentsView;

  // Focus comes back to the canvas when a conversation, settings or the launcher closes from the
  // keyboard (it was lost with the panel): the card of what was open, else what had focus on the
  // canvas before. Not after a click (`lib/input-modality.ts`).
  const lastCanvasFocus = useRef<HTMLElement | null>(null);
  useEffect(() => {
    const on = (e: FocusEvent) => {
      const t = e.target as HTMLElement | null;
      if (t && root.current?.contains(t) && !t.closest("[data-panel], [role=dialog]")) lastCanvasFocus.current = t;
    };
    document.addEventListener("focusin", on);
    return () => document.removeEventListener("focusin", on);
  }, []);
  const wasShown = useRef<AgentsView>(shown);
  useEffect(() => {
    const before = wasShown.current;
    wasShown.current = shown;
    if (!isPage(shown) || isPage(before)) return;
    // A touch screen shows the tapped card's finger-sized tools (globals.css, `data-tapped`): the
    // tap that opened what just closed (Escape, ×, Back) did its job, so the canvas comes back clear.
    const touch = window.matchMedia("(hover: none)").matches;
    if (touch) for (const el of document.querySelectorAll("[data-card][data-tapped]")) el.removeAttribute("data-tapped");
    const key = before.kind === "thread" ? `t:${before.thread}` : before.kind === "settings" && before.target !== "owner" ? before.target : null;
    const t = setTimeout(() => {
      const a = document.activeElement;
      // Focus left in a panel that is sliding out is lost too (it goes with the panel).
      if ((a && a !== document.body && a.isConnected && !a.closest("[data-panel][data-state=closing]")) || !lastInputWasKeyboard()) return;
      // A focused card shows its tools there too: focus goes back only where they don't cover the canvas.
      if (touch) return;
      const card = key ? root.current?.querySelector<HTMLElement>(`[data-card][data-key="${CSS.escape(key)}"]`) : null;
      const opener = lastCanvasFocus.current?.isConnected ? lastCanvasFocus.current : null;
      // Settings go back to what opened them (a card's ⋯, the sidebar's project menu), a conversation to its card.
      const back = before.kind === "settings" ? (opener ?? card) : (card ?? opener);
      back?.focus({ preventScroll: true });
    }, 0);
    return () => clearTimeout(t);
  }, [shown]);
  const startNew = useCallback((project?: string, opts?: { machine?: string; at?: { x: number; y: number } }) => {
    const r = root.current?.getBoundingClientRect();
    const at = opts?.at && r ? { x: Math.round(opts.at.x - r.left), y: Math.round(opts.at.y - r.top) } : undefined;
    setAgentsView({ kind: "new", ...(project ? { project } : {}), ...(opts?.machine ? { machine: opts.machine } : {}), ...(at ? { at } : {}) });
  }, []);
  const focus = useCallback(
    (key: string) => {
      if (key.startsWith("t:")) return openThread(key.slice(2));
      if (key.startsWith("x:")) {
        showTerminal(key.slice(2));
        showCommand(key.slice(2));
      }
      pendingFocus.current = key;
      setAgentsView(placeOf(client.data, agentsSurface.get().page, key));
      // Again once the canvas has the node (and has measured it). A command opens on its machine's
      // card: that only has to be in view.
      for (const ms of [80, 420]) setTimeout(() => (key.startsWith("x:") ? canvas.current?.reveal(key) : canvas.current?.focus(key)), ms);
    },
    [client, openThread],
  );
  // The desktop app's Agents window: status for the tray, and its links.
  useDesktop(chrome === "window" && !demo ? data : null, focus);
  useEffect(
    () =>
      chrome === "window"
        ? onDesktopDeepLink((link) => {
            if (link.kind === "agents") setAgentsView({ kind: "canvas" });
            else if (link.kind === "new") startNew();
            else if (link.kind === "settings") setAgentsView({ kind: "settings", target: "owner" });
          })
        : undefined,
    [chrome, startNew],
  );

  // "Focus on this project only": the project's own page, until Escape or the way back in the bar.
  const focusProject = useCallback((project: string | null) => {
    setAgentsView(project ? { kind: "project", project } : { kind: "canvas" });
    // The tap that drilled in did its job: its card's finger-sized tools would cover the next view.
    for (const el of document.querySelectorAll("[data-card][data-tapped]")) el.removeAttribute("data-tapped");
  }, []);
  // Stable, for the memoised sidebar.
  const showAll = useCallback(() => focusProject(null), [focusProject]);
  const openAddMachine = useCallback(() => setAdding("any"), []);
  // Settings' search points here ("sandbox", "add machine").
  useEffect(() => {
    window.addEventListener(ADD_MACHINE_EVENT, openAddMachine);
    return () => window.removeEventListener(ADD_MACHINE_EVENT, openAddMachine);
  }, [openAddMachine]);
  // Its machine or project was removed: back to where the others are.
  const missing = onlyMachine ? !data.machines.has(onlyMachine) : !!focused && !data.projects.has(focused);
  const pageGone = useGone(onlyMachine ?? focused, !missing, snap.conn === "live" && snap.loaded !== false);
  useEffect(() => {
    if (pageGone) setAgentsView(onlyMachine ? { kind: "machines" } : { kind: "canvas" });
  }, [pageGone, onlyMachine]);
  const prefs = useOwnerSettings(services?.settings, client.owner, data.settings?.revision ?? 0);
  // The model picker's favourites and recent models follow the owner (a share's replay has no services).
  useModelPrefsSync(prefs, services ? prefs.save : null);
  // Many threads at once: the bulk actions, and "Next that needs me" (N, ⌘K) in every layout:
  // the longest-waiting thread's conversation, then the next, round to the first.
  const bulk = useBulk(client);
  // For surfaces off the page's bar (the Shelf): stable, so the context doesn't change with progress.
  const bulkNow = useRef(bulk);
  bulkNow.current = bulk;
  const runBulk = useCallback<NonNullable<AgentsCtx["bulk"]>>((spec, ids) => bulkNow.current.run(spec, ids), []);
  const ctx: AgentsCtx = useMemo(
    () => ({ client, owner: client.owner, demo, openThread, close, startNew, focus, focusProject, services, sandboxes, phone, prefs, bulk: runBulk }),
    [client, demo, openThread, close, startNew, focus, focusProject, services, sandboxes, phone, prefs, runBulk],
  );

  const nextNeedsMe = useCallback(() => {
    const d = client.data;
    const order = needsMe(d, rowsOf(d, { now: Date.now(), showArchived: false, filter: {}, focused }));
    const v = agentsSurface.get().view;
    const next = nextOf(order, v.kind === "thread" ? v.thread : null);
    if (next) openThread(next);
    else showInboxToast({ text: "Nothing needs you right now" });
  }, [client, focused, openThread]);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey || e.shiftKey || e.repeat || e.key !== "n") return;
      const el = e.target as HTMLElement | null;
      if (el && (el.isContentEditable || /^(INPUT|SELECT|TEXTAREA)$/.test(el.tagName) || el.closest(".xterm, [role=dialog], [role=menu], [role=listbox]"))) return;
      e.preventDefault();
      nextNeedsMe();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [nextNeedsMe]);

  // ⌘N / ⌘⇧O (T3's `chat.new`): the launcher, except in a terminal. ⌘, (T3's "Settings…"): the
  // owner's settings beside the canvas; the header control does it on other pages, this on the
  // full page and the desktop app's Agents window.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey && e.key === ",") {
        e.preventDefault();
        setAgentsView({ kind: "settings", target: "owner" });
        return;
      }
      if (!isNewAgentKey(e) || (e.target as HTMLElement | null)?.closest?.(".xterm")) return;
      e.preventDefault();
      startNew();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [startNew]);

  // A card's handle dropped on the canvas: the launcher there for that project or machine, or a
  // fork of that thread (T3's fork from the latest point), opened beside the canvas.
  const [launchError, setLaunchError] = useState<string | null>(null);
  useEffect(() => {
    if (!launchError) return;
    const t = setTimeout(() => setLaunchError(null), 5000);
    return () => clearTimeout(t);
  }, [launchError]);
  const onLaunch = useCallback(
    (source: string, at: { x: number; y: number }) => {
      const id = source.slice(2);
      if (source.startsWith("p:")) startNew(id, { at });
      else if (source.startsWith("m:")) startNew(undefined, { machine: id, at });
      else if (source.startsWith("t:")) {
        const m = client.data.threads.get(id)?.machine;
        if (!m) return;
        client
          .run<{ type: "created"; id: string }>(m, { type: "thread.fork", thread: id }, "created")
          .then((r) => openThread(r.id))
          .catch((e: Error) => setLaunchError(`Couldn't fork: ${e.message}`));
      }
    },
    [client, startNew, openThread],
  );

  // Escape: back to the canvas, and from the canvas back to the previous page. Not while typing, except in
  // an empty composer (it has focus in a conversation, so Escape would never leave otherwise). A
  // page opened straight into a conversation (a change page's link) goes back to that page; one that was
  // opened from the canvas and reloaded is still the canvas's.
  const enteredAt = useRef(onClose && shown.kind === "thread" && !openedFromPage() ? shown.thread : null);
  if (enteredAt.current && !(shown.kind === "thread" && shown.thread === enteredAt.current)) enteredAt.current = null;
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented) return;
      const el = e.target as HTMLElement | null;
      if (el?.closest(".xterm, [role=dialog], [role=listbox], [role=menu]")) return;
      // The innermost thing open in a conversation first (a diff, a confirm, a form), even from a field.
      if (closeTopLayer()) {
        e.preventDefault();
        return;
      }
      // An empty search box (settings') isn't typing: its first Escape cleared it, the next closes.
      const emptySearch = el instanceof HTMLInputElement && el.type === "search" && el.value === "";
      const typing = el && !emptySearch && (el.isContentEditable || /^(INPUT|SELECT)$/.test(el.tagName) || (el.tagName === "TEXTAREA" && (el as HTMLTextAreaElement).value !== ""));
      if (typing) return;
      // The automations sheet goes up one level; from its list, it closes.
      if (shown.kind === "automations") (sheetBack.current ?? close)();
      else if (enteredAt.current) onClose?.();
      else if (!isPage(shown)) close();
      else if (shown.kind !== "canvas") setAgentsView(up(shown));
      else onClose?.();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [shown, close, onClose]);

  // ⌘K: the command palette, while the agents are showing (T3's `commandPalette.toggle`). It
  // comes first, so the dashboard's own ⌘K ("Ask roll") stays for other pages. A terminal
  // keeps Ctrl+K (kill to the end of the line).
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (!(e.metaKey || e.ctrlKey) || e.shiftKey || e.altKey || e.key.toLowerCase() !== "k") return;
      if (!e.metaKey && (e.target as HTMLElement | null)?.closest?.(".xterm")) return;
      e.preventDefault();
      togglePalette();
    };
    window.addEventListener("keydown", onKey, true);
    return () => {
      window.removeEventListener("keydown", onKey, true);
      closePalette();
    };
  }, []);

  const onSandbox = useCallback(
    (m: { id: string }) => {
      setAdding(false);
      focus(`m:${m.id}`);
    },
    [focus],
  );

  const all = rolling(data);
  // Focused on one project: its counts only.
  const inFocus = (thread: string) => {
    const r = data.threads.get(thread);
    return focused ? r?.value.project === focused : !onlyMachine || r?.machine === onlyMachine;
  };
  const working = all.busy.filter((t) => inFocus(t.id));
  const requests = all.requests.filter((r) => inFocus(r.thread));
  const toggleAutomations = useCallback(() => shown.kind === "automations" ? closeAgentsView() : setAgentsView({ kind: "automations" }), [shown.kind]);
  // Notices nobody saw (A12): the automations button says so and opens them.
  const unseen = useUnseenNotices(client, services.automations);
  const newNotices = unseen > 0 ? `${unseen} new notice${unseen === 1 ? "" : "s"}` : "";
  const openAutomations = useCallback(
    () => (unseen > 0 && shown.kind !== "automations" ? setAgentsView({ kind: "automations", list: "notices" }) : toggleAutomations()),
    [unseen, shown.kind, toggleAutomations],
  );
  // A (no modifiers, not typing, nothing open over the canvas): the automations sheet, like the ⚡ button.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey || e.shiftKey || e.repeat || e.key.toLowerCase() !== "a") return;
      const el = e.target as HTMLElement | null;
      if (el && (el.isContentEditable || /^(INPUT|SELECT|TEXTAREA)$/.test(el.tagName) || el.closest(".xterm, [role=dialog], [role=menu], [role=listbox]"))) return;
      e.preventDefault();
      openAutomations();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [openAutomations]);
  const archived = [...data.threads.values()].filter((r) => r.value.archived_at !== null).length;
  const display = views.current.display;
  const bots = useSandboxBots(demo ? null : client.owner, data.machines, chrome === "window");
  // Count each bot once, just as it appears on its machine. Its requests open in chat.
  const botCount = (status: "running" | "waiting") => focused ? 0 : botsInView(data, bots, { ...views.only, status: [status] }, display, Date.now()).count;
  const running = working.filter((t) => t.status !== "waiting").length + botCount("running");
  const asking = botCount("waiting");
  const direction = directionOf(display, phone);
  const { setDisplay } = views;
  const setDirection = useCallback((d: Direction) => setDisplay(withDirection(display, phone, d)), [setDisplay, display, phone]);
  const host: PaletteHost = useMemo(
    () => ({
      addMachine: () => setAdding("any"),
      showArchived,
      toggleArchived: () => setShowArchived((s) => !s),
      archived,
      fit: () => canvas.current?.fit(),
      views: views.views,
      view: views.current.id,
      selectView: views.select,
      direction,
      setDirection,
      display,
      setDisplay,
      deleteView: (id: string) => {
        views.select(ALL);
        views.update((d) => deleteView(d, id));
      },
      focused,
      focusProject,
      scale: { display, setDisplay, nextNeedsMe, bulk: bulk.run },
    }),
    [showArchived, archived, views, direction, setDirection, display, setDisplay, focused, focusProject, nextNeedsMe, bulk.run],
  );
  const hint = useSyncExternalStore(noSubscribe, () => newAgentHint(navigator.platform), () => "⌘N");
  // On a machine's or a project's page, there.
  const on = onlyMachine && reachable(data.machines.get(onlyMachine)?.value) ? onlyMachine : undefined;
  const end = (
    <>
      <button
        onClick={() => startNew(focused ?? undefined, on ? { machine: on } : undefined)}
        className="ml-1 inline-flex h-7 items-center gap-1.5 rounded-md bg-fg pr-2.5 pl-2 @max-[640px]/agents-header:ml-0.5 @max-[640px]/agents-header:w-7 @max-[640px]/agents-header:justify-center @max-[640px]/agents-header:px-0 text-[12.5px] font-medium tracking-[-0.01em] text-bg shadow-card inset-shadow-[0_1px_0_rgb(255_255_255/0.25)] transition-[opacity,scale] duration-150 hover:opacity-90 active:scale-[0.97]"
        title={on || focused ? `New agent ${focused ? "in" : "on"} ${place?.name}` : `New agent (${hint})`}
      >
        <Plus className="size-3.5" strokeWidth={2} />
        <span className="@max-[640px]/agents-header:sr-only">New agent</span>
      </button>
      {onClose && phone && (
        <>
          <span className="mx-1 h-4 w-px bg-line-2 max-sm:hidden" aria-hidden />
          <IconButton label="Close (Esc)" onClick={onClose}>
            <X className="size-4" strokeWidth={1.75} />
          </IconButton>
        </>
      )}
    </>
  );

  const status = ((): [dot: string, label: string] => {
    // "All idle" only when it's true: not beside something waiting, not with every machine offline.
    const anyOnline = [...data.machines.values()].some((r) => reachable(r.value));
    if (snap.conn === "error") return ["bg-danger", snap.loaded === false ? "Not loaded" : (snap.error ?? "Can't reach roll")];
    if (snap.conn !== "live") return ["bg-subtle", "Reconnecting…"];
    if (running) return ["pulse-dot bg-accent", `${running} running`];
    if (asking) return ["bg-accent", phone ? "Waiting" : asking === 1 ? "1 bot needs you" : `${asking} bots need you`];
    if (!data.machines.size) return ["bg-subtle", "No machines yet"];
    if (!anyOnline) return ["bg-subtle", data.machines.size === 1 ? "Machine offline" : "Machines offline"];
    return ["bg-ok", requests.length ? "Nothing running" : "All idle"];
  })();
  const more = (
    <Menu
      label="More"
      trigger={<MoreHorizontal className="size-4" strokeWidth={1.75} />}
      items={[
        phone && { label: shown.kind === "automations" ? "Close automations" : newNotices ? `Automations · ${newNotices}` : "Automations", icon: <Zap />, onSelect: openAutomations },
        (phone || quiet) && { label: "Add a machine", icon: <Server />, onSelect: () => setAdding("any") },
        phone && { label: "Settings", icon: <Settings />, onSelect: () => setAgentsView({ kind: "settings", target: "owner" }) },
        archived > 0 && { label: `${showArchived ? "Hide" : "Show"} archived (${archived})`, icon: <Archive />, onSelect: () => setShowArchived((s) => !s) },
        // In the agents' own settings (it was a page outside the agents, the general dashboard's).
        !demo && !quiet && { label: "Shared links", icon: <Share2 />, onSelect: () => openSettings("owner", "Shared links") },
      ]}
    />
  );
  // What the dashboard's sidebar says beside its places (`agents-space.ts`).
  const loaded = snap.loaded !== false;
  const team = [...bots.values()].flat();
  const needsCount = all.requests.length + team.filter((b) => b.kind === "asks").length;
  const runningCount = all.busy.filter((t) => t.status !== "waiting").length + team.filter((b) => b.kind === "working").length;
  useLayoutEffect(() => {
    if (dashboard) saySpace(loaded ? { needs: needsCount, running: runningCount, machines: data.machines.size, notices: unseen } : { needs: undefined, running: undefined, machines: undefined, notices: undefined });
  }, [dashboard, loaded, needsCount, runningCount, data.machines.size, unseen]);
  const lists = useMemo(() => <MachineLists data={data} onAdd={setAdding} />, [data]);
  // The canvas's own controls stand in the page's one line, between its name and New agent.
  const [bar, setBar] = useState<HTMLElement | null>(null);

  return (
    <AgentsLayer><AgentsContext.Provider value={ctx}>
      <div ref={attachRoot} className="relative flex h-full min-h-0 flex-col bg-bg text-fg">
        {/* The full window drives the logo itself (in the dashboard, the shell already does). */}
        {chrome === "window" && <MarkDriver client={client} />}
        <div className="flex min-h-0 flex-1 flex-col">
          {!quiet && (
          <header className="@container/agents-header chrome-in relative z-10 flex h-12 shrink-0 items-center gap-3 pr-2 pl-2 max-sm:gap-2 max-sm:pr-1 max-sm:pl-1" data-drag-region data-titlebar>
            <span className="flex shrink-0 items-center gap-2.5 max-sm:gap-1.5">
              {menu}
              {!dashboard && <SidebarToggle open={sidebar} onToggle={() => setSidebar(!sidebar)} />}
              {!dashboard && <WindowHome />}
              <h2 className="min-w-0 truncate text-[14px] font-[590] tracking-[-0.02em]">{page.kind === "canvas" && !dashboard ? SPACE : pageTitle(page, data)}</h2>
              {!demo && (
                <span data-nodrag>
                  <OwnerSwitcher owner={client.owner} admin={admin} className="w-36 @max-[1010px]/agents-header:w-auto" />
                </span>
              )}
            </span>
            <span className="h-4 w-px shrink-0 bg-line-2 max-sm:hidden" aria-hidden />
            {/* What gives way as the header itself narrows (a docked panel does it in a wide window too), so nothing covers
                anything: the search shortens (1100), the owner is their picture (1010), what waits is its number (910), the
                search is its icon (820), the words show only whole (715: else on a second line, clipped), New agent is its + (640). */}
            <span className="flex min-w-0 items-center gap-2 text-[12.5px] text-muted @max-[715px]/agents-header:h-[22px] @max-[715px]/agents-header:flex-1 @max-[715px]/agents-header:flex-wrap @max-[715px]/agents-header:overflow-y-clip">
              <span className="flex h-[22px] shrink-0 items-center" title={status[1]}>
                <span className={`size-1.5 rounded-full ${status[0]}`} aria-hidden />
              </span>
              <span className="truncate @max-[715px]/agents-header:order-1">{status[1]}</span>
              {requests.length > 0 && (
                <button
                  onClick={() => openThread(requests[0].thread)}
                  aria-label={`${requests.length} waiting for you`}
                  className="inline-flex h-[22px] shrink-0 items-center gap-1.5 rounded-full border border-accent/30 bg-accent/10 pr-2 pl-1 text-[11.5px] @max-[910px]/agents-header:pr-1 font-medium text-accent transition-colors duration-150 hover:bg-accent/20"
                  data-nodrag
                >
                  <span className="grid h-4 min-w-4 place-items-center rounded-full bg-accent px-1 font-mono text-[10px] font-semibold text-white tabular-nums">{requests.length}</span>
                  <span className="@max-[910px]/agents-header:hidden">waiting for you</span>
                </button>
              )}
              {demo && <span className="shrink-0 rounded-[5px] @max-[715px]/agents-header:hidden border border-line-2 px-1.5 text-[10px] leading-[18px] font-medium tracking-[0.06em] text-subtle uppercase">Demo</span>}
            </span>
            <span className="ml-auto flex shrink-0 items-center gap-0.5 text-muted" data-nodrag>
              {/* A docked chat can leave the canvas narrow even in a wide window. */}
              <button
                onClick={() => openPalette()}
                className="mr-2 max-sm:mr-0 flex h-7 w-60 items-center gap-2 rounded-md border border-line bg-fg/[0.03] pr-1 pl-2.5 text-[12.5px] text-subtle inset-shadow-highlight transition-colors duration-150 hover:border-line-2 hover:bg-fg/[0.05] hover:text-muted @max-[1100px]/agents-header:w-44 @max-[820px]/agents-header:w-7 @max-[820px]/agents-header:justify-center @max-[820px]/agents-header:border-0 @max-[820px]/agents-header:bg-transparent @max-[820px]/agents-header:px-0"
                title="Search, run an action, or say what to do (⌘K)"
                aria-label="Command palette"
              >
                <Search className="size-3.5 shrink-0" strokeWidth={1.75} />
                <span className="min-w-0 flex-1 truncate text-left @max-[820px]/agents-header:hidden">Search or ask agents…</span>
                <kbd className="rounded-[4px] border border-line-2 bg-fg/[0.04] px-1 font-sans text-[10.5px] leading-[16px] text-subtle @max-[820px]/agents-header:hidden">⌘K</kbd>
              </button>
              {/* On a phone these are under More; the bar keeps its room for what is live. */}
              <span className="flex max-sm:hidden">
                <IconButton label={shown.kind === "automations" ? "Close automations (A)" : newNotices ? `Automations (A): ${newNotices}` : "Automations (A)"} active={shown.kind === "automations"} onClick={openAutomations}>
                  <span className="relative grid place-items-center">
                    <Zap className="size-4" strokeWidth={1.75} />
                    {unseen > 0 && <span className="absolute -top-0.5 -right-0.5 size-1.5 rounded-full bg-accent" aria-hidden />}
                  </span>
                </IconButton>
                <IconButton label="Add a machine" onClick={() => setAdding("any")}>
                  <Server className="size-4" strokeWidth={1.75} />
                </IconButton>
                <IconButton label="Settings (⌘,)" onClick={() => setAgentsView({ kind: "settings", target: "owner" })}>
                  <Settings className="size-4" strokeWidth={1.75} />
                </IconButton>
              </span>
              {more}
              {end}
            </span>
          </header>
          )}
          <div className="relative flex min-h-0 flex-1">
            <ThreadsSidebar data={data} open={sidebar} setOpen={setSidebar} phone={phone} openThread={shown.kind === "thread" ? shown.thread : null} only={dashboard ? null : focused} onShowAll={showAll} onAddMachine={openAddMachine} inline={dashboard} below={lists} here={focused ?? undefined} />
            {/* The canvas and the right sheet beside it; the sheet slides in past its right edge. */}
            <div className="relative flex min-h-0 min-w-0 flex-1 overflow-x-clip">
            {/* The working area: an inset panel one step up from the chrome (Linear's inverted L). It
                folds to nothing (still mounted) under a maximized builder, as the sheet grows over it. */}
            <div
              data-waiting={(phone && isPage(shown) && layoutOf(display) === "canvas" && requests.length > 0) || undefined}
              data-folded={wide || undefined}
              inert={wide}
              aria-hidden={wide || undefined}
              className={`relative flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-canvas ${phone ? "" : quiet ? (wide ? "opacity-0" : "") : `mb-2 rounded-xl border-line transition-[margin,border-width,opacity] duration-[260ms] ease-(--ease-drawer) motion-reduce:transition-none ${wide ? "mx-0 border-0 opacity-0" : "mx-2 border"}`}`}
            >
              {quiet && (
                <header className="@container/agents-header relative z-10 flex min-h-[43px] shrink-0 items-start border-b border-line" data-drag-region data-titlebar>
                  {!demo && <span className="flex h-[43px] shrink-0 items-center gap-2 pl-4 max-sm:hidden" data-nodrag><Here /></span>}
                  <div ref={setBar} className="flex min-w-0 flex-1" />
                  <span className="flex h-[43px] shrink-0 items-center gap-0.5 pr-2 pl-1 text-muted" data-nodrag>
                    {snap.conn !== "live" && (
                      <span aria-live="polite" className="mr-1.5 flex max-w-56 items-center gap-2 text-[12px]">
                        <i aria-hidden className={`size-1.5 shrink-0 rounded-full ${status[0]}`} />
                        <span className="truncate">{status[1]}</span>
                      </span>
                    )}
                    {!demo && <OwnerSwitcher owner={client.owner} admin={admin} className="mr-1 w-36 @max-[1010px]/agents-header:w-auto" />}
                    <IconButton label="Command palette" title="Search, run an action, or say what to do (⌘K)" onClick={() => openPalette()}>
                      <Search className="size-4" strokeWidth={1.75} />
                    </IconButton>
                    {more}
                    {end}
                  </span>
                </header>
              )}
              {/* Live beside the automations sheet; hidden (still mounted) under a maximized builder. */}
              <div className="min-h-0 flex-1">
                    <CanvasView
                      bar={quiet ? bar : undefined}
                      canvasRef={canvas}
                      data={data}
                      bots={bots}
                      showArchived={showArchived}
                      views={views}
                      direction={direction}
                      onDirection={setDirection}
                      page={page}
                      focused={focused}
                      onFocus={focusProject}
                      pendingFocus={pendingFocus}
                      visible={shown.kind !== "new" && !wide && !(phone && shown.kind === "automations")}
                      selected={selected}
                      highlighted={shown.kind === "automations" ? highlighted : undefined}
                      phone={phone}
                      onLaunch={onLaunch}
                      keepClear={dock}
                      zoomBar={setZoomBar}
                      bulk={bulk}
                      onAddMachine={snap.loaded !== false && data.machines.size === 0 && snap.conn !== "connecting" ? openAddMachine : undefined}
                      onAdd={setAdding}
                      onElsewhere={focus}
                    />
              </div>
              {snap.loaded === false && (
                <div className="absolute inset-0 z-10 bg-canvas">
                  <FirstLoad client={client} error={snap.error} status={snap.errorStatus} failed={snap.conn === "error"} />
                </div>
              )}
              <AnimatePresence initial={false}>{launchError && <LaunchError key={launchError} text={launchError} />}</AnimatePresence>
              {/* Beside an open conversation too (the canvas narrows; the draft stays); on a phone, under what's waiting. */}
              {/* A phone's "Waiting for you" rides over the canvas; a list or board has them under Needs you (it covered 40% of them). */}
              {data.machines.size > 0 && <PromptBar ref={dock} zoomBar={zoomBar} on={{ machine: onlyMachine ?? (focused ? data.projects.get(focused)?.machine : undefined), project: focused ?? undefined }} above={phone && isPage(shown) && layoutOf(display) === "canvas" && requests.length > 0 && <PhoneWaiting client={client} requests={requests} />} />}
            </div>
            <RightDock
              phone={phone}
              wide={wide}
              top={quiet}
              pane={
                shown.kind === "thread" && threadOpen
                  ? {
                      key: `thread:${shown.thread}`,
                      label: "Conversation",
                      node: (
                        <Conversation
                          thread={threadOpen.value}
                          machine={data.machines.get(threadOpen.machine)?.value}
                          pin={phone ? undefined : conversationPin(views, threadOpen.value.id)}
                          start={phone && (
                            <IconButton label="Close the conversation (Esc)" onClick={close}>
                              <ArrowLeft className="size-4" />
                            </IconButton>
                          )}
                          end={!phone && (
                            <IconButton label="Close the conversation (Esc)" onClick={close}>
                              <X className="size-4" />
                            </IconButton>
                          )}
                        />
                      ),
                    }
                  : shown.kind === "settings"
                    ? { key: `settings:${shown.target}`, label: "Settings", node: <SettingsPanel target={shown.target} onClose={close} /> }
                    : shown.kind === "automations"
                      ? {
                          key: "automations",
                          label: "Automations",
                          node: <AutomationsSheet view={shown} phone={phone} maximized={maximized} setMaximized={setMaximized} backRef={sheetBack} onHighlight={setHighlighted} />,
                        }
                      : null
              }
            />
            </div>
          </div>
        </div>
        <Notices />
        <SelectionHost data={data} />
        <ProjectDialogs />
        {addMachine.value && <AddMachineDialog key={addMachine.key} open={addMachine.open} onExited={addMachine.onExited} onClose={() => setAdding(false)} onCreated={onSandbox} initial={addMachine.value === "any" ? undefined : addMachine.value} />}
        {launcher.value && (
          <Launcher
            key={launcher.key}
            open={launcher.open}
            onExited={launcher.onExited}
            container={rootEl}
            project={launcher.value.project}
            machine={launcher.value.machine}
            at={launcher.value.at}
            onClose={close}
          />
        )}
        <CommandPalette host={host} />
        <ThreadMenuHost />
        <GatewayPopupHost />
        <GatewayMeHost api={services.gateway} agentsOwner={client.owner} load={loadMe} />
      </div>
    </AgentsContext.Provider></AgentsLayer>
  );
}

const MAXIMIZED = "roll:agents:automations-maximized";

/** The automations builder filling the working area (T3's maximized right panel), per device. */
function useMaximized(): [boolean, (on: boolean) => void] {
  const [on, setOn] = useState(false);
  useEffect(() => {
    try {
      setOn(localStorage.getItem(MAXIMIZED) === "1");
    } catch {
      // Not remembered.
    }
  }, []);
  const set = useCallback((next: boolean) => {
    setOn(next);
    try {
      localStorage.setItem(MAXIMIZED, next ? "1" : "0");
    } catch {
      // Not remembered.
    }
  }, []);
  return [on, set];
}

function MarkDriver({ client }: { client: AgentsClient }) {
  useMarkDriver(useAgentsSnapshot(client));
  return null;
}

/**
 * Why a drop on the canvas didn't launch: rises in, and after 5 s sinks back out the way it came
 * (it vanished), no longer announced or in the way as it goes.
 */
function LaunchError({ text }: { text: string }) {
  const reduced = useReducedMotion();
  const present = useIsPresent();
  return (
    <motion.p
      role={present ? "alert" : undefined}
      aria-hidden={!present || undefined}
      inert={!present}
      initial={{ opacity: 0, y: 6 }}
      animate={{ opacity: 1, y: 0, transition: reduced ? { duration: 0 } : POP_IN }}
      exit={{ opacity: 0, y: 6, transition: reduced ? { duration: 0 } : POP_OUT }}
      className="absolute bottom-4 left-4 z-10 rounded-lg border border-danger/40 bg-panel px-3 py-2 text-[12px] text-danger"
    >
      {text}
    </motion.p>
  );
}

/** The full window's way back to the rest of roll. */
function WindowHome() {
  const { state } = useMarkState();
  return (
    <Link href="/dashboard" className="flex items-center" aria-label="roll" title="Open roll" data-nodrag>
      <HorizonMark state={state} size={22} label="roll" />
    </Link>
  );
}

/**
 * Memoised: the surface renders for things beside the canvas too (⌘B, a panel, a toast), and each
 * render of this one renders every card again (~200 at 200 threads).
 */
const CanvasView = memo(CanvasViewBody);

/** What the canvas's cards read (`CanvasCard`), from the canvas view. */
interface CardInputs {
  data: AgentsData;
  bots: SandboxBots;
  facts: (t: Thread) => ThreadFacts;
  view: CanvasViews["current"];
  toggle: (kind: PinRec["kind"], id: string) => void;
  resize: CanvasViews["resize"];
  folded: CanvasFolds["folded"];
  /** Forks and subagents on their thread's card (`absorbChildren`). */
  inside: ReadonlyMap<string, InsideRow[]>;
  /** The commands on each machine's card (`foldCommands`); `null`: the view hides terminals. */
  commands: ReadonlyMap<string, readonly string[]> | null;
}

/** The newest `CardInputs`, and who to tell when they change. */
class CardStore {
  private subs = new Set<() => void>();
  constructor(public current: CardInputs) {}
  subscribe = (fn: () => void) => {
    this.subs.add(fn);
    return () => void this.subs.delete(fn);
  };
  notify() {
    for (const fn of this.subs) fn();
  }
}

/**
 * Everything a card shows, from its inputs: it renders again only when one of these changed.
 * Cards that read the whole store while rendering (folds, requests, pins: a few) take `data`.
 */
function cardDeps(i: CardInputs, n: GraphNode): readonly unknown[] {
  const { data } = i;
  const machine = data.machines.get(n.machine)?.value;
  switch (n.kind) {
    case "machine":
      return [data.machines.get(n.id)?.value, data.projects, i.bots.get(n.id), !i.commands, i.toggle, ...(i.commands?.get(n.key) ?? []).map((t) => data.terminals.get(t)?.value)];
    case "project":
      // Its stats count its threads and their runs; its providers are its machine's.
      return [data.projects.get(n.id)?.value, machine, data.threads, data.runs];
    case "thread": {
      const t = data.threads.get(n.id)?.value;
      const f = t && i.facts(t);
      return [t, machine, f?.project, f?.lastRun, f?.pending, f?.terminals, f?.orchestrated, i.view, i.toggle, i.inside.get(n.key)];
    }
    case "subagent":
      return [data.nodes, data.threads, data.projects];
    case "terminal":
      return [data.terminals.get(n.id)?.value, machine, i.view, i.toggle];
    case "group":
      return [n.children.filter((c) => c.startsWith("t:")).length, i.folded.get(n.key)];
    case "fold":
    case "request":
    case "pin":
      return [data, i.view, i.toggle, i.resize];
    case "access":
      // It reads the canvas's model access (`AccessProvider`), not the store.
      return [];
  }
}

const sameDeps = (a: readonly unknown[], b: readonly unknown[]) => a.length === b.length && a.every((x, k) => Object.is(x, b[k]));

/** One card on the canvas, rendering from the store when its own inputs change (`cardDeps`). */
const CanvasCard = memo(function CanvasCard({ node: n, store }: { node: GraphNode; store: CardStore }) {
  const last = useRef<readonly unknown[] | null>(null);
  const snapshot = () => {
    const next = cardDeps(store.current, n);
    if (last.current && sameDeps(last.current, next)) return last.current;
    last.current = next;
    return next;
  };
  useSyncExternalStore(store.subscribe, snapshot, snapshot);
  const { data, facts, view, toggle, resize, folded, inside } = store.current;
  const machine = data.machines.get(n.machine)?.value;
  switch (n.kind) {
    case "machine": {
      const m = data.machines.get(n.id)?.value;
      if (!m) return null;
      const { commands } = store.current;
      const terminals = (commands?.get(n.key) ?? []).flatMap((t) => data.terminals.get(t)?.value ?? []);
      return <MachineNode machine={m} bots={store.current.bots.get(n.id)} commands={commands ? { terminals, onPin: (t) => toggle("terminal", t) } : undefined} />;
    }
    case "project": {
      const p = data.projects.get(n.id)?.value;
      return p ? <ProjectNode project={p} machine={machine} /> : null;
    }
    case "thread": {
      const t = data.threads.get(n.id)?.value;
      if (!t) return null;
      // Its pins lead the card's own tools (one toolbar) and its menu.
      const pins = [
        { kind: "conversation" as const, id: n.id, label: "the conversation" },
        { kind: "diff" as const, id: n.id, label: "the diff" },
      ];
      return (
        <ThreadCard
          thread={t}
          machine={machine}
          {...facts(t)}
          inside={inside.get(n.key)}
          section={n.parent?.startsWith("g:") ? n.parent.split(":")[2] : null}
          tools={<PinButtons view={view} items={pins} onToggle={toggle} />}
          menu={() => pinEntries(view, pins, toggle)}
        />
      );
    }
    case "subagent": {
      const node = [...data.nodes.values()].map((m) => m.get(n.id)).find(Boolean)?.value;
      return node ? <SubagentNode node={node} /> : null;
    }
    case "request": {
      const r = data.requests.get(n.id)?.value;
      return r ? <RequestNode request={r} /> : null;
    }
    case "terminal": {
      const t = data.terminals.get(n.id)?.value;
      if (!t) return null;
      return (
        <PinTools view={view} onToggle={toggle} items={[{ kind: "terminal", id: n.id, label: "the terminal" }]} extra={<><FoldTerminal terminal={t} /><CloseTerminal terminal={t} machine={machine} /></>}>
          <TerminalNode terminal={t} machine={machine} />
        </PinTools>
      );
    }
    case "fold":
      return n.key === FOLDED_MACHINES ? <FoldedMachines /> : <FoldedThreads container={n.id} />;
    case "group": {
      const fold = folded.get(n.key);
      return <StatusHeader group={n.id as StatusGroup} count={n.children.filter((c) => c.startsWith("t:")).length + (fold?.expanded === false ? fold.threads.length : 0)} />;
    }
    case "pin": {
      const p = pinOf(view, n.key);
      if (!p) return null;
      const props = { pin: p, onUnpin: () => toggle(p.kind, p.id), onResize: (w: number, h: number) => resize(p, w, h) };
      if (p.kind === "terminal") {
        const t = data.terminals.get(p.id)?.value;
        return t ? <PinnedTerminal {...props} terminal={t} machine={machine} /> : null;
      }
      const t = data.threads.get(p.id)?.value;
      if (!t) return null;
      return p.kind === "conversation" ? <PinnedConversation {...props} thread={t} machine={machine} /> : <PinnedDiff {...props} thread={t} machine={machine} />;
    }
    case "access":
      return <AccessNode cardKey={n.key} />;
  }
});

function CanvasViewBody({
  bar,
  page,
  canvasRef,
  data,
  bots,
  showArchived,
  views,
  direction,
  onDirection,
  focused,
  onFocus,
  pendingFocus,
  visible,
  selected,
  highlighted,
  phone,
  onLaunch,
  keepClear,
  zoomBar,
  bulk,
  onAddMachine,
  onAdd,
  onElsewhere,
}: {
  /** In the dashboard: where its controls stand (the page's one line); `null` until that's there. Unset: over the canvas. */
  bar?: HTMLElement | null;
  /** Which of the space's places the canvas is. */
  page: SpacePage;
  canvasRef: React.RefObject<CanvasHandle | null>;
  data: AgentsClient["data"];
  bots: SandboxBots;
  showArchived: boolean;
  views: CanvasViews;
  direction: Direction;
  onDirection: (d: Direction) => void;
  /** The project filling the canvas, if one does. */
  focused: string | null;
  onFocus: (project: string | null) => void;
  pendingFocus: React.RefObject<string | null>;
  visible: boolean;
  selected?: string;
  /** More cards to mark as open beside the canvas (a run's threads in the automations sheet). */
  highlighted?: readonly string[];
  phone: boolean;
  onLaunch?: (source: string, at: { x: number; y: number }) => void;
  keepClear?: React.RefObject<HTMLElement | null>;
  zoomBar?: React.Ref<HTMLDivElement>;
  bulk: Bulk;
  /** No machines yet: the canvas shows its one way to add the first. */
  onAddMachine?: () => void;
  /** The toolbar's "+ Add": a machine, opening on the way picked. */
  onAdd?: (way: AddWay) => void;
  /** Show a card this place doesn't have where it is. */
  onElsewhere: (key: string) => void;
}) {
  const { client, owner, readOnly } = useAgents();
  const view = views.current;
  const machine = page.kind === "machines" ? page.machine : undefined;
  // The machines alone, every one a card.
  const cards = page.kind === "machines" && !machine;
  // Deferred: the field updates at once and the canvas follows in an interruptible render (each
  // key re-laid out every card: ~150 ms a key at 200 threads).
  const picked = useMemo(() => (views.only ? { ...views.filter, ...views.only } : views.filter), [views.filter, views.only]);
  const filter = useDeferredValue(picked);
  // The same threads as a list or a board (the view's layout). The canvas isn't mounted under them:
  // kept hidden it rendered every card again on each record of the stream (at 1000 threads that
  // was most of every frame); its frame is remembered per view, so it comes back where it was.
  const layout = layoutOf(view.display);
  const canvasShown = layout === "canvas";
  const settle = useCallback((ids: readonly string[]) => bulk.run({ kind: "settle" }, ids), [bulk]);
  const collection = useCollection({
    data: layout === "canvas" ? EMPTY_DATA : data,
    filter,
    display: view.display,
    setDisplay: views.setDisplay,
    showArchived,
    focused,
    open: selected?.startsWith("t:") ? selected.slice(2) : null,
    phone,
    storageKey: viewStorageKey(owner, view.id),
    settle,
  });
  // ⌘A picks every thread the view shows, whatever its layout (the list and the board take it
  // themselves while they have focus): on the canvas, or just after picking a view's tab, it
  // selected the page's text instead.
  useEffect(() => {
    if (!visible || readOnly) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || !(e.metaKey || e.ctrlKey) || e.altKey || e.shiftKey || e.key.toLowerCase() !== "a") return;
      const el = e.target as HTMLElement | null;
      if (el && (el.isContentEditable || /^(INPUT|SELECT|TEXTAREA)$/.test(el.tagName) || el.closest(".xterm, [data-panel], [role=dialog], [role=menu], [role=listbox]"))) return;
      e.preventDefault();
      selection.toggleAll(rowsOf(data, { now: Date.now(), showArchived, filter, focused }).map((r) => r.id));
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [visible, readOnly, data, showArchived, filter, focused]);
  // A pinned conversation answers its thread's requests itself.
  const expanded = useMemo(() => pinnedConversations(view), [view]);
  // The open conversation's terminals are in its drawer: not a second time on the canvas.
  const docked = selected?.startsWith("t:") ? selected.slice(2) : null;
  // Only the canvas needs the graph (the list and the board are rows).
  const graphData = canvasShown ? data : EMPTY_DATA;
  // A sign-in's terminal is driven from its card: on the canvas only once asked for ("Show terminal").
  const hidden = useSignInTerminals();
  const whole = useMemo(() => deriveGraph(graphData, { showArchived, expanded, docked, hidden, finished: true }), [graphData, showArchived, expanded, docked, hidden]);
  const display = view.display;
  const visibleBots = useMemo(() => botsInView({ machines: data.machines }, bots, filter, display, Date.now()).byMachine, [data.machines, bots, filter, display]);
  // An explicit reveal (a deep link, ⌘K) can show a project hidden by Display
  // without changing the saved view or putting the canvas into single-project mode.
  const [revealedProject, revealProject] = useState<string | null>(null);
  useEffect(() => revealProject(null), [view.id, display.hide?.includes("emptyProjects")]);
  const viewed = useMemo(() => {
    const now = Date.now();
    if (cards) return machineCards(whole, data, filter);
    const g = applyView(whole, data, { filter, pins: view.pins }, now, focused ? [] : visibleBots.keys());
    // The machines what's shown runs on; Everything has the others too.
    const used = new Set(g.edges.filter((e) => e.from.startsWith("m:") && e.to.startsWith("p:")).map((e) => e.from.slice(2)));
    return applyDisplay(g, display, {
      keepProject: (id) => id === focused || id === revealedProject || !!filter.projects?.includes(id) || !!data.projects.get(id)?.value.clone_status,
      // Idle: nothing going on and nothing unseen (a finished run you haven't opened stays).
      idle: (id) => {
        const t = data.threads.get(id)?.value;
        if (!t) return false;
        const runs = runsOf(data, id);
        const last = t.active_run ? data.runs.get(t.active_run)?.value : runs[runs.length - 1];
        return !isBusy(t.status) && t.status !== "error" && t.pending_requests === 0 && !threadDone(t, last);
      },
      keepMachine: (id) => page.kind === "canvas" || visibleBots.has(id) || used.has(id),
      name: (k) => data.projects.get(k.slice(2))?.value.name ?? k,
    });
  }, [whole, data, filter, view.pins, display, focused, revealedProject, visibleBots, cards, page.kind]);
  // Arranged by project: a machine's card has no projects on it, they stand on their own.
  const loose = !byMachine(display);
  const narrowed = useMemo(() => (focused ? focusOn(viewed, `p:${focused}`) : viewed), [viewed, focused]);
  // Kept while its shape is (`sameGraph`): the canvas renders again only when that changes.
  const shaped = useRef<Graph | null>(null);
  // Where machines reach models: cards in a column of their own, lines from the machines that use
  // them (`components/agents/access.tsx`). Not inside one project's space.
  const machines = useMemo(() => [...data.machines.values()].map((r) => r.value), [data.machines]);
  const access = useAccess(machines, (k) => (shaped.current?.nodes.has(k) ? canvasRef.current?.reveal(k) : onElsewhere(k)));
  // The canvas at scale (docs/code/agents.md, "Canvas"): the overview shows each project's work
  // that matters now and folds its quiet threads into one card; drilled into a project (its space,
  // `focused`), its threads sit under status headers and only long Done and Quiet groups fold.
  const [expandedFolds, setExpandedFolds] = useState<ReadonlySet<string>>(() => new Set());
  // Threads and sandboxes asked for (a deep link, ⌘K) keep their card while they're shown.
  const [asked, setAsked] = useState<ReadonlySet<string>>(() => new Set());
  // Everything: the sandboxes with nothing on them are one card. Looked for, each has its own.
  const wasFolded = useRef(false);
  const boxes = useMemo(() => {
    if (page.kind !== "canvas" || !isEmptyFilter(filter)) return { graph: narrowed, machines: [] };
    const used = new Set([...[...data.projects.values(), ...data.threads.values()].map((r) => r.machine), ...visibleBots.keys(), ...access.links.flatMap((l) => (l.kind === "hosts" ? l.from.slice(2) : []))]);
    const bare = (id: string) => {
      const box = data.machines.get(id)?.value.sandbox;
      return !!box && box.status !== "failed" && !used.has(id) && !asked.has(id) && selected !== `m:${id}`;
    };
    return foldMachines(narrowed, bare, wasFolded.current ? FLEET_STAYS : FLEET + 1);
  }, [narrowed, page.kind, filter, data.projects, data.threads, data.machines, visibleBots, access.links, asked, selected]);
  useEffect(() => void (wasFolded.current = boxes.machines.length > 0), [boxes]);
  const folds = useMemo(() => {
    const newest = newestRuns(data);
    const highlight = new Set(highlighted ?? []);
    const keep = (id: string) => {
      const t = data.threads.get(id)?.value;
      return !!t && (isBusy(t.status) || t.status === "error" || t.pending_requests > 0 || id === docked || asked.has(id) || highlight.has(`t:${id}`));
    };
    const space = focused ? `p:${focused}` : null;
    // A thread whose fork or subagent failed shows it on its card (`absorbChildren`), so it's grouped as failed.
    const failedUnder = new Set<string>();
    for (const r of data.threads.values()) if (r.value.status === "error" && r.value.lineage) failedUnder.add(r.value.lineage.parent);
    const grouped = space
      ? groupByStatus(boxes.graph, space, (id) => {
          const t = data.threads.get(id)!.value;
          if (waitingOnYou(data).has(id)) return "needs";
          if (isBusy(t.status)) return "running";
          if (t.status === "error" || failedUnder.has(id)) return "failed";
          return threadDone(t, newest.get(id)) ? "done" : "quiet";
        })
      : boxes.graph;
    return foldQuiet(grouped, {
      shown: (n) => (space ? (n.kind === "group" && (n.id === "done" || n.id === "quiet") ? SHOWN_IN_GROUP : null) : n.kind === "project" ? SHOWN_THREADS : null),
      keep,
      activity: (id) => {
        const t = data.threads.get(id)?.value;
        const r = newest.get(id);
        return t ? Math.max(t.created_at, r?.requested_at ?? 0, r?.completed_at ?? 0) : 0;
      },
      expanded: expandedFolds,
    });
  }, [boxes.graph, data, docked, asked, highlighted, expandedFolds, focused]);
  const foldsCtx: CanvasFolds = useMemo(
    () => ({
      folded: folds.folded,
      machines: boxes.machines,
      toggle: (container) =>
        setExpandedFolds((prev) => {
          const next = new Set(prev);
          if (!next.delete(container)) next.add(container);
          return next;
        }),
      drill: (project) => onFocus(project),
      drilled: focused,
      enter: (id) => setAgentsView({ kind: "machines", machine: id }),
      entered: machine,
      loose,
    }),
    [folds.folded, boxes.machines, onFocus, focused, machine, loose],
  );
  const folded = folds.graph;
  // What Fit frames when everything is too much to read: work going on, waiting on you or failed.
  // Read when used, so the canvas and the cards' tools keep one callback while records stream.
  // As the card says it: its own run, a change that conflicts or fails, a fork or subagent on it.
  const latest = useRef(data);
  const latestInside = useRef<ReadonlyMap<string, InsideRow[]>>(new Map());
  useLayoutEffect(() => {
    latest.current = data;
  });
  const matters = useCallback((key: string) => {
    if (!key.startsWith("t:")) return false;
    const t = latest.current.threads.get(key.slice(2))?.value;
    if (!t) return false;
    if (isBusy(t.status) || t.status === "error" || t.pending_requests > 0) return true;
    if (t.change && changeTone(t.change.status) === "bad") return true;
    return !!latestInside.current.get(key)?.some((r) => r.status !== "done" && r.status !== "idle");
  }, []);
  // Forks and subagents show on their thread's card, not as cards of their own.
  const absorbed = useMemo(() => absorbChildren(folded), [folded]);
  // The commands on a machine show on its card too, not as cards that come and go.
  const folding = useMemo(() => foldCommands(absorbed.graph), [absorbed.graph]);
  const host = useSameMap(useMemo(() => new Map([...absorbed.host, ...folding.host]), [absorbed.host, folding.host]));
  // Everything and Machines have all of them; anywhere else, only what the machines there go through or host.
  const accessCards = useMemo(() => (page.kind === "canvas" || cards ? access.cards : access.cards.filter((c) => access.links.some((l) => l.to === c.key && folding.graph.nodes.has(l.from)))), [access.cards, access.links, page.kind, cards, folding.graph]);
  const withCards = useMemo(() => (canvasShown ? withAccess(folding.graph, accessCards) : folding.graph), [folding.graph, accessCards, canvasShown]);
  const graph = useMemo(() => (shaped.current = sameGraph(shaped.current, withCards)), [withCards]);
  // By project no tree says where a project runs: a line to its machine does.
  const runs = useMemo(() => (loose ? whole.edges.flatMap((e): CanvasLink[] => (e.from.startsWith("m:") && e.to.startsWith("p:") ? [{ key: `${e.to}>${e.from}`, from: e.to, to: e.from, kind: "runs", state: "on", tint: e.tint }] : [])) : []), [whole.edges, loose]);
  const links = useMemo(() => [...runs, ...access.links].filter((l) => graph.nodes.has(l.from) && graph.nodes.has(l.to)), [runs, access.links, graph]);
  const inside = useMemo(() => insideRows(data, absorbed.inside), [data, absorbed.inside]);
  useLayoutEffect(() => {
    latestInside.current = inside;
  });
  const { setDisplay } = views;
  const projects: CanvasProjects = useMemo(
    () => ({
      kept: (p) => !!display.keep?.includes(p),
      keep: readOnly ? undefined : (p, on) => setDisplay(keepProject(display, p, on)),
    }),
    [display, readOnly, setDisplay],
  );
  // F on a card focuses its project (again: everything); Escape lets go first.
  useEffect(() => {
    if (!visible) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.metaKey || e.ctrlKey || e.altKey || e.defaultPrevented) return;
      const el = e.target as HTMLElement | null;
      // Only on the canvas: the side panel, fields and popups keep their keys.
      if (el?.closest?.("input, textarea, [contenteditable], .xterm, [data-panel], [role=dialog], [role=menu], [role=listbox]")) return;
      if (e.key === "Escape" && focused) {
        e.preventDefault();
        e.stopPropagation();
        onFocus(null);
        return;
      }
      if (e.key !== "f") return;
      const key = el?.closest<HTMLElement>("[data-card]")?.dataset.key;
      const project = key ? projectOf(viewed, key) : null;
      if (!project && !focused) return;
      e.preventDefault();
      onFocus(focused ? null : project!.slice(2));
      // Keep the card focused once the canvas has redrawn.
      if (key) setTimeout(() => (document.querySelector<HTMLElement>(`[data-card][data-key="${CSS.escape(key)}"] [data-drag][tabindex='0']`) ?? document.querySelector<HTMLElement>(`[data-card][data-key="${CSS.escape(key)}"]`))?.focus({ preventScroll: true }), 0);
    };
    // Capture: before Escape leaves the page.
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [visible, focused, viewed, onFocus]);
  // Enter on a machine or project card goes into it, as a click does; in its own place, its settings.
  const onOpen = useCallback(
    (key: string) => {
      const id = key.slice(2);
      if (key.startsWith("m:")) setAgentsView(id === machine ? { kind: "settings", target: key } : { kind: "machines", machine: id });
      else if (key.startsWith("p:")) setAgentsView(id === focused ? { kind: "settings", target: key } : { kind: "project", project: id });
      else return false;
      return true;
    },
    [machine, focused],
  );
  // Pinned conversations and diffs need their thread's detail.
  const followed = view.pins
    .filter((p) => p.kind !== "terminal" && data.threads.has(p.id))
    .map((p) => p.id)
    .sort()
    .join();
  useEffect(() => {
    client.follow("pins", followed ? followed.split(",") : []);
  }, [client, followed]);
  useEffect(() => () => client.unfollow("pins"), [client]);
  // A card just pinned comes into view once it's laid out (another view's pins aren't new).
  const pinsSeen = useRef<{ view: string; keys: Set<string> } | null>(null);
  useEffect(() => {
    const keys = new Set(view.pins.map(pinKey));
    const before = pinsSeen.current;
    pinsSeen.current = { view: view.id, keys };
    if (!before || before.view !== view.id) return;
    const added = [...keys].filter((k) => !before.keys.has(k));
    if (!added.length) return;
    const t = setTimeout(() => canvasRef.current?.reveal(added[added.length - 1]), 320);
    return () => clearTimeout(t);
  }, [view.id, view.pins, canvasRef]);
  // Sent to its own place once: not again if it isn't there either.
  const elsewhere = useRef<string | null>(null);
  // Show a node asked for before the canvas had it (a deep link, a new sandbox).
  useEffect(() => {
    const k = pendingFocus.current;
    if (!k || !visible) return;
    if (!graph.nodes.has(host.get(k) ?? k)) {
      // A project hidden by Display still opens when asked for explicitly.
      if (k.startsWith("p:") && display.hide?.includes("emptyProjects") && whole.nodes.has(k) && revealedProject !== k.slice(2)) {
        revealProject(k.slice(2));
        return;
      }
      // A quiet thread folded into its project's card: it keeps a card of its own while asked for.
      if (k.startsWith("t:") && !asked.has(k.slice(2)) && [...folds.folded.values()].some((f) => f.threads.includes(k.slice(2)))) {
        setAsked((prev) => new Set(prev).add(k.slice(2)));
        return;
      }
      // A sandbox folded with the others, or a terminal on one: it too.
      const box = k.startsWith("m:") ? k : whole.nodes.get(k)?.parent;
      if (box && boxes.machines.includes(box.slice(2)) && !asked.has(box.slice(2))) {
        setAsked((prev) => new Set(prev).add(box.slice(2)));
        return;
      }
      // Not in this view: All has everything.
      if (whole.nodes.has(k) && pendingFocus.current !== elsewhere.current) onElsewhere((elsewhere.current = k));
      return;
    }
    pendingFocus.current = null;
    for (const ms of [60, 420]) setTimeout(() => (host.has(k) ? canvasRef.current?.reveal(k) : canvasRef.current?.focus(k)), ms);
  });
  const { togglePin } = views;
  const toggle = useCallback(
    (kind: PinRec["kind"], id: string) => togglePin(kind, id, (p: PinRec) => (p.kind === "terminal" ? latest.current.terminals.has(p.id) : latest.current.threads.has(p.id))),
    [togglePin],
  );
  const facts = useThreadFacts(data);
  // What the cards read. Each card picks its own inputs from it (`CanvasCard`), so a streamed
  // record renders its own card, and the canvas renders again only when the graph's shape changed:
  // rendering every card's slot on each batch was ~1,700 components (tasks of 20–40 ms at 1000 threads).
  const { resize } = views;
  const commands = display.hide?.includes("terminals") ? null : folding.commands;
  const inputs = useMemo<CardInputs>(() => ({ data, bots: visibleBots, facts, view, toggle, resize, folded: folds.folded, inside, commands }), [data, visibleBots, facts, view, toggle, resize, folds.folded, inside, commands]);

  const [cardStore] = useState(() => new CardStore(inputs));
  // Set while rendering, so cards rendering in this pass read it; the others hear of it below.
  cardStore.current = inputs;
  const nameOf = useCallback((key: string) => cardStore.current.data.machines.get(key.slice(2))?.value.name, [cardStore]);
  useLayoutEffect(() => cardStore.notify(), [cardStore, inputs]);
  const render = useCallback((n: GraphNode) => <CanvasCard node={n} store={cardStore} />, [cardStore]);
  const sizeOf = useCallback(
    (n: GraphNode): Size => {
      if (n.kind !== "pin") return defaultSize(n);
      const p = pinOf(view, n.key);
      return p ? { w: p.w, h: p.h } : { w: 520, h: 600 };
    },
    [view],
  );
  const empty = graph.nodes.size === 0 && whole.nodes.size > 0;
  // What this layout shows: the bulk bar says how many selected threads it doesn't.
  const shownIds = useMemo(() => new Set(layout === "canvas" ? [...graph.nodes.values()].filter((n) => n.kind === "thread").map((n) => n.id) : collection.rows.map((r) => r.id)), [layout, graph, collection.rows]);
  const viewsBar = <ViewsBar place={page.kind === "canvas" ? undefined : <PlaceBar page={page} data={data} phone={phone} />} title={bar === undefined ? undefined : "Everything"} views={views} data={data} bots={bots} active={visible} phone={phone} reveal={(k) => canvasRef.current?.reveal(k)} focused={focused ?? undefined} />;
  return (
    <div className="flex h-full min-h-0 flex-col">
      {bar === undefined ? viewsBar : bar && createPortal(viewsBar, bar)}
      <BulkBar data={data} bulk={bulk} phone={phone} visible={shownIds} />
      <div className="relative min-h-0 flex-1">
        {layout !== "canvas" && (
          <div key={layout} className="fade-in absolute inset-0">
            <ThreadCollection layout={layout} collection={collection} />
          </div>
        )}
        {onAddMachine && !readOnly && <AddFirstMachine onAdd={onAddMachine} />}
        {canvasShown && (
        <AccessProvider value={access.ctx}>
        <CanvasProjectsProvider value={projects}>
          <CanvasFoldsProvider value={foldsCtx}>
          <AgentsCanvas
            ref={canvasRef}
            graph={graph}
            storageKey={viewStorageKey(owner, view.id)}
            fleeting={page.kind === "needs" || page.kind === "running"}
            hosted={loose && !cards}
            order={view.order}
            onOrder={views.setOrder}
            fitKey={`${JSON.stringify(filter)}|${focused ?? ""}|${display.group ?? ""}|${display.hide?.join() ?? ""}|${display.density ?? ""}`}
            direction={direction}
            onDirection={onDirection}
            density={display.density}
            onOpen={onOpen}
            render={render}
            defaultSize={sizeOf}
            active={visible}
            selected={selected}
            highlighted={highlighted}
            matters={matters}
            nameOf={nameOf}
            onLaunch={onLaunch}
            keepClear={keepClear}
            zoomBar={zoomBar}
            host={host}
            links={links}
            onConnect={access.ctx.editable ? (m, card) => access.ctx.connect(m, card) : undefined}
            onDisconnect={access.ctx.editable ? access.onDisconnect : undefined}
            tools={onAdd && !readOnly && <AddMenu onMachine={onAdd} hasGateway={access.cards.some((c) => c.kind === "gateway")} onPool={access.addPool} hasPool={access.hasPool} onModelAccess={access.addModelAccess} />}
            overlay={empty && <EmptyView name={view.id === ALL ? null : view.name} only={filter.status?.length === 1 ? filter.status[0] : undefined} filtered={!!views.only && !isEmptyFilter(views.filter)} onAll={() => (view.id === ALL || (views.only && !isEmptyFilter(views.filter)) ? views.setFilter({}) : views.select(ALL))} />}
          />
          </CanvasFoldsProvider>
        </CanvasProjectsProvider>
        {access.layer}
        </AccessProvider>
        )}
      </div>
    </div>
  );
}

/** `next`, or the one before while it says the same: the canvas renders again for another map. */
function useSameMap(next: ReadonlyMap<string, string>): ReadonlyMap<string, string> {
  const kept = useRef(next);
  if (kept.current !== next && (kept.current.size !== next.size || [...next].some(([k, v]) => kept.current.get(k) !== v))) kept.current = next;
  return kept.current;
}

const EMPTY_DATA = emptyData();

/** A view that picks nothing right now: say so calmly, and the way back to everything. */
function EmptyView({ name, only, filtered, onAll }: { name: string | null; only?: StatusFilter; filtered: boolean; onAll: () => void }) {
  const [says, how] = filtered
    ? ["Nothing here matches the filter", "Agents show up here as soon as they match."]
    : only === "waiting"
      ? ["Nothing is waiting on you", "Requests show up here the moment an agent asks."]
      : only === "running"
        ? ["Nothing is running", "Agents show up here the moment they start working."]
        : [name ? `Nothing in ${name} right now` : "No threads match the filter", "Threads show up here as soon as they match."];
  return (
    <div className="fade-in pointer-events-none absolute inset-0 grid place-items-center px-6 text-center">
      <div className="pointer-events-auto space-y-2">
        <p className="text-[13.5px] font-medium tracking-[-0.01em]">{says}</p>
        <p className="text-[12.5px] text-subtle">{how}</p>
        <button onClick={onAll} className="text-[12.5px] text-accent hover:underline">
          {name && !filtered ? "Show all" : "Clear the filter"}
        </button>
      </div>
    </div>
  );
}

/**
 * How long a conversation asked for may take to arrive: a new thread's or a fork's record comes on
 * the stream after the command's reply, and opening it then mustn't count as "gone".
 */
export const ARRIVAL_GRACE_MS = 5000;

/**
 * Whether the open conversation `id` is gone: it was here and isn't any more (deleted), or it
 * never arrived within [`ARRIVAL_GRACE_MS`] (a link to one that isn't this owner's, or long gone).
 */
function useGone(id: string | null, present: boolean, live: boolean): boolean {
  const [seen, setSeen] = useState<string | null>(null);
  const [late, setLate] = useState<string | null>(null);
  useEffect(() => {
    if (id && present) setSeen(id);
  }, [id, present]);
  useEffect(() => {
    if (!id || present || !live) return;
    const t = setTimeout(() => setLate(id), ARRIVAL_GRACE_MS);
    return () => clearTimeout(t);
  }, [id, present, live]);
  return !!id && !present && live && (seen === id || late === id);
}

/** Pin the conversation to the current canvas view. */
function conversationPin(views: CanvasViews, thread: string) {
  const pinned = isPinned(views.current, "conversation", thread);
  const where = views.current.id === ALL ? "canvas" : views.current.name;
  return {
    label: pinned ? `Unpin from ${where}` : `Pin to ${where}`,
    icon: pinned ? <PinOff /> : <Pin />,
    onSelect: () => views.togglePin("conversation", thread),
  };
}

function defaultSize(n: GraphNode): Size {
  switch (n.kind) {
    case "machine":
      return { w: 272, h: 120 };
    case "project":
      return { w: 272, h: 64 };
    case "thread":
      return { w: 296, h: THREAD_H };
    case "subagent":
      return { w: 240, h: 72 };
    case "request":
      return { w: 296, h: 170 };
    case "terminal":
      return { w: 620, h: 380 };
    case "pin":
      return { w: 520, h: 600 };
    case "fold":
      return n.key === FOLDED_MACHINES ? { w: 272, h: 72 } : { w: 296, h: THREAD_H };
    case "group":
      return { w: 296, h: 40 };
    case "access":
      return { w: 240, h: 112 };
  }
}

/** A phone: the oldest of the requests waiting where the canvas is, answerable right here with one tap. */
function PhoneWaiting({ client, requests }: { client: AgentsClient; requests: Request[] }) {
  const data = client.data;
  const [folded, setFolded] = useState(false);
  const keyboard = useKeyboard();
  const q = requests[0];
  const t = data.threads.get(q.thread);
  // Folds to one line over the prompt bar, so the canvas under it can be read and moved (its zoom
  // bar moves to the top while this shows: `data-waiting`).
  if (folded)
    return (
      <button
        onClick={() => setFolded(false)}
        aria-label={`${requests.length} waiting for you: show`}
        className="rise flex h-11 w-full items-center gap-2 rounded-full border border-outline bg-raised px-4 text-left text-[13px] shadow-pop"
      >
        <span className="size-1.5 shrink-0 rounded-full bg-accent" aria-hidden />
        <span className="min-w-0 flex-1 truncate">{t?.value.title ?? "Waiting for you"}</span>
        {requests.length > 1 && <span className="shrink-0 font-mono text-[12px] text-accent">+{requests.length - 1}</span>}
        <ChevronUp className="size-4 shrink-0 text-muted" />
      </button>
    );
  return (
    <div
      className="rise relative max-h-[55dvh] overflow-y-auto rounded-2xl border border-outline bg-raised px-3.5 py-3 shadow-pop"
      // With the keyboard up, what's left of the screen above the prompt bar; typing an answer
      // keeps Previous and Submit in sight.
      style={keyboard.inset ? { maxHeight: Math.max(160, keyboard.visible - 132) } : undefined}
      onFocus={(e) => {
        if (!(e.target instanceof HTMLInputElement || e.target instanceof HTMLTextAreaElement)) return;
        const submit = e.target.closest("form")?.querySelector<HTMLElement>("button[type=submit]");
        requestAnimationFrame(() => submit?.scrollIntoView({ block: "nearest" }));
      }}
      aria-label="Waiting for you"
      data-phone-waiting
    >
      <button onClick={() => setFolded(true)} aria-label="Fold" title="Fold" className="absolute top-1.5 right-1.5 grid size-9 place-items-center rounded-full text-muted hover:text-fg">
        <ChevronDown className="size-4" />
      </button>
      <PendingRequest
        request={q}
        data={data}
        onOpen={() => setAgentsView({ kind: "thread", thread: q.thread })}
        extra={requests.length > 1 && <span className="shrink-0 font-mono text-accent">+{requests.length - 1}</span>}
        onRespond={(response) => client.run(t!.machine, { type: "request.respond", request: q.id, response })}
      />
    </div>
  );
}

/**
 * No machines yet: the canvas as it is, with one tile where the first machine's card will be. It
 * opens "Add a machine" (your computer, or a sandbox roll hosts). Under it, quietly, the way to a
 * first agent: a machine, a project on it, an agent in the project. No page of its own, no demo.
 */
function AddFirstMachine({ onAdd }: { onAdd: () => void }) {
  return (
    <div className="fade-in pointer-events-none absolute inset-0 z-[1] flex flex-col items-center justify-center gap-3 px-6">
      <button
        onClick={onAdd}
        className="group pointer-events-auto flex w-[296px] max-w-full items-center gap-3 rounded-xl border border-dashed border-line-3 bg-panel/60 p-3 text-left transition-colors duration-150 hover:border-accent/50 hover:bg-panel focus-visible:border-accent/60 focus-visible:outline-none"
      >
        <span className="grid size-8 shrink-0 place-items-center rounded-lg border border-line-2 bg-panel-2 text-muted inset-shadow-highlight transition-colors duration-150 group-hover:text-fg">
          <Plus className="size-4" strokeWidth={1.75} />
        </span>
        <span className="min-w-0 leading-tight">
          <span className="block text-[13.5px] font-[590] tracking-[-0.015em]">Add a machine</span>
          <span className="mt-0.5 block text-[12px] text-subtle">A sandbox roll runs, or your computer</span>
        </span>
      </button>
      <ol className="flex items-center gap-2 text-[11.5px] text-subtle" aria-label="Your first agent">
        {["A machine", "A project on it", "An agent"].map((step, i) => (
          <li key={step} className="flex items-center gap-2">
            {i > 0 && <span aria-hidden className="h-px w-4 bg-line-2" />}
            <span className={`grid size-4 place-items-center rounded-full border font-mono text-[9.5px] ${i === 0 ? "border-accent/60 text-accent" : "border-line-2"}`}>{i + 1}</span>
            {step}
          </li>
        ))}
      </ol>
    </div>
  );
}
