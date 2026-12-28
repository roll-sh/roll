/**
 * The threads sidebar left of the canvas (docs/code/agents.md, "Settling"), T3 Code's sidebar:
 * each project's threads, active first with their status, then the snoozed, settled and archived
 * shelves (collapsed, remembered; T3 keeps its archive in settings, roll beside each project). A
 * row opens its conversation in the side panel; its menu and the conversation's settle, un-settle,
 * snooze, wake, archive, unarchive and delete. Each action shows T3's undo notice
 * (`showThreadUndoNotice.ts`: one at a time, Undo or ⌘Z). ⌘⇧S settles the open thread and opens
 * the next (T3's settle and advance), ⌘B shows or hides the sidebar. The rules are
 * `lib/agents-inbox.ts`; the daemon keeps the state.
 */

import { AlarmClock, AlarmClockOff, Archive, ArchiveRestore, Check, ChevronDown, Eraser, ChevronRight, MoreHorizontal, PanelLeft, PanelLeftClose, Plus, Undo2, X } from "lucide-react";
import { memo, startTransition, useCallback, useContext, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { cloneLabel, reachable, type Command, type Machine, type MachineId, type Project, type Thread } from "@/lib/agents-api";
import { openProjectDialog } from "@/lib/agents-project-dialogs";
import {
  cantPark,
  inbox,
  nextAfter,
  restoreOf,
  shelfOf,
  rowStatusLabel,
  SETTLED_FIRST,
  SETTLED_PAGE,
  shortAgo,
  snoozeFor,
  snoozeLeft,
  snoozePresets,
  type InboxRow,
  type ProjectInbox,
  type RowStatus,
  type SnoozeUnit,
} from "@/lib/agents-inbox";
import { runsOf, type AgentsData } from "@/lib/agents-store";
import { useSpace } from "@/lib/agents-space";
import { agentsSurface, closeAgentsView, setAgentsView } from "@/lib/agents-surface";
import { useReducedMotion } from "@roll/brand";
import { AnimatePresence, motion, useIsPresent } from "motion/react";
import { POP_IN, POP_OUT } from "@/lib/agents-motion";
import { EdgeSheet, useAfterFirstFrame } from "./edge-sheet";
import { useMachineActions } from "./machine-actions";
import { Menu as ActionsMenu, type MenuItem as MenuEntry } from "./menu";
import { useProjectActions } from "./project-actions";
import { Dialog, useKept } from "./ui/dialog";
import { Collapse } from "./animated-height";
import { useFlip, useFold } from "./list-motion";
import { Segmented } from "./ui";
import { useAgents } from "./use-agents";
import { onThreadContextMenu, ThreadMenuButton, useThreadMenuOpen } from "./thread-menu";
import { Tip } from "./ui/tooltip";
import { selectFromClick, useSelected } from "@/lib/agents-selection";
import { CloseShellMenu } from "../shell-context";
import { SectionHead, useFolded } from "../workspace/side-section";
import { MachineIcon, ProjectIcon } from "./identity";

const OPEN_KEY = "roll:agents:sidebar";
type Parked = "snoozed" | "settled" | "archived";
const SHELF_KEY = (shelf: Parked) => `roll:agents:sidebar:${shelf}-expanded`;
const COLLAPSED_KEY = "roll:agents:sidebar:collapsed";
/** Active rows rendered with the key press that opens the sidebar: more than a tall screen shows. */
const FIRST_ROWS = 40;

function stored(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

function store(key: string, value: string) {
  try {
    localStorage.setItem(key, value);
  } catch {
    // Not remembered.
  }
}

/** Whether the sidebar shows: closed until asked for (⌘B, the header button), then remembered on a computer. */
export function useSidebarOpen(phone: boolean): [boolean, (open: boolean) => void] {
  const [open, setOpen] = useState(false);
  useEffect(() => setOpen(!phone && stored(OPEN_KEY) === "1"), [phone]);
  const set = useCallback(
    (next: boolean) => {
      setOpen(next);
      if (!phone) store(OPEN_KEY, next ? "1" : "0");
    },
    [phone],
  );
  return [open, set];
}

/** The header's button that shows or hides the sidebar. */
export function SidebarToggle({ open, onToggle }: { open: boolean; onToggle: () => void }) {
  const label = `${open ? "Hide" : "Show"} threads (⌘B)`;
  return (
    <button
      type="button"
      onClick={onToggle}
      title={label}
      aria-label={label}
      aria-pressed={open}
      className={`grid size-7 place-items-center rounded-md text-subtle transition hover:bg-panel-2 hover:text-fg ${open ? "text-fg" : ""}`}
      data-nodrag
    >
      {open ? <PanelLeftClose className="size-4" strokeWidth={1.5} /> : <PanelLeft className="size-4" strokeWidth={1.5} />}
    </button>
  );
}

// ── actions ──

interface Toast {
  text: string;
  undo?: () => void;
  error?: boolean;
}

// One notice at a time for the whole page (T3's undo notice): an action anywhere (the sidebar, a
// project's shelf on the canvas, the conversation's menu, ⌘K) replaces the last one.
let toastNow: (Toast & { key: number }) | null = null;
let toastKey = 0;
const toastSubs = new Set<() => void>();
export function showInboxToast(toast: Toast | null) {
  toastNow = toast && { ...toast, key: ++toastKey };
  for (const f of toastSubs) f();
}
const subscribeToast = (f: () => void) => {
  toastSubs.add(f);
  return () => {
    toastSubs.delete(f);
  };
};

/**
 * Where the notice goes: over the canvas's column, above its prompt bar (centred on the page, it
 * covered an open conversation's composer); with no canvas showing (a phone's conversation, where
 * the waiting request's Approve is at the bottom), under the header.
 */
function toastPlace(): { top: boolean; left: number | null; bottom: number | null } {
  if (typeof document === "undefined") return { top: false, left: null, bottom: null };
  const canvas = document.querySelector('[aria-label="Agents canvas"]');
  const r = canvas?.getBoundingClientRect();
  // Showing: what's on top at its middle is the canvas (a phone's conversation covers it).
  const hit = r && r.width > 0 && typeof document.elementFromPoint === "function" ? document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2) : null;
  if (!r || !hit || !canvas!.contains(hit)) return { top: true, left: null, bottom: null };
  // Just above the prompt bar (and what waits above it), however tall it is.
  const bar = document.querySelector("[data-prompt-bar]")?.getBoundingClientRect();
  const bottom = bar && bar.height ? Math.round(window.innerHeight - bar.top + 8) : null;
  return { top: false, left: Math.round(r.left + r.width / 2), bottom };
}

/** The undo notice: 5 s (T3's), longer for an error; Undo or ⌘Z undoes it. Rendered once, by the sidebar. */
export function InboxToast() {
  const toast = useSyncExternalStore(subscribeToast, () => toastNow, () => null);
  useEffect(() => {
    if (!toast) return;
    const t = setTimeout(() => toastNow?.key === toast.key && showInboxToast(null), toast.error ? 6000 : 5000);
    return () => clearTimeout(t);
  }, [toast]);
  useEffect(() => {
    if (!toast?.undo) return;
    // The notice claims ⌘Z, even in a text field (a keyboard settle opens the next thread with
    // its composer focused), until any other key or edit hands it back (T3's
    // `threadUndoClaimsShortcut`).
    let claimed = true;
    const onKey = (e: KeyboardEvent) => {
      if (["Meta", "Control", "Shift", "Alt"].includes(e.key)) return;
      const undoKey = (e.metaKey || e.ctrlKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === "z";
      if (!undoKey) {
        claimed = false;
        return;
      }
      if (e.defaultPrevented) return;
      // Otherwise text fields keep their own undo.
      const el = e.target as HTMLElement | null;
      if (!claimed && el?.closest?.("input, textarea, [contenteditable=true], .xterm")) return;
      e.preventDefault();
      toast.undo?.();
      showInboxToast(null);
    };
    const onInput = () => {
      claimed = false;
    };
    window.addEventListener("keydown", onKey, true);
    window.addEventListener("input", onInput, true);
    return () => {
      window.removeEventListener("keydown", onKey, true);
      window.removeEventListener("input", onInput, true);
    };
  }, [toast]);
  // It rises in and sinks back out (it vanished); a new one replaces it the same way.
  return <AnimatePresence initial={false}>{toast && <UndoNotice key={toast.key} toast={toast} />}</AnimatePresence>;
}

function UndoNotice({ toast }: { toast: NonNullable<typeof toastNow> }) {
  const reduced = useReducedMotion();
  const present = useIsPresent();
  const [at] = useState(toastPlace);
  const t = reduced ? { duration: 0 } : POP_IN;
  return (
    <motion.div
      // Going, it's out of the way at once: no longer announced, and Undo no longer takes a click.
      role={present ? "status" : undefined}
      aria-hidden={!present || undefined}
      data-place={at.top ? "top" : "bottom"}
      inert={!present}
      initial={{ opacity: 0, y: at.top ? -6 : 6 }}
      animate={{ opacity: 1, y: 0, transition: t }}
      exit={{ opacity: 0, y: at.top ? -6 : 6, transition: reduced ? { duration: 0 } : POP_OUT }}
      style={{ ...(at.left === null ? {} : { left: at.left }), ...(at.bottom === null ? {} : { bottom: at.bottom }) }}
      className={`fixed left-1/2 z-[70] flex max-w-[calc(100vw-2rem)] -translate-x-1/2 items-center gap-3 rounded-lg border border-pop px-3 py-2 text-[12.5px] shadow-pop inset-shadow-highlight glass ${
        at.top ? "top-[calc(env(safe-area-inset-top)+3.75rem)]" : "bottom-[calc(max(1rem,env(safe-area-inset-bottom))+4.75rem)]"
      }`}
    >
      <span className={`min-w-0 truncate ${toast.error ? "text-danger" : "text-fg"}`}>{toast.text}</span>
      {toast.undo && (
        <button
          type="button"
          title="Undo (⌘Z)"
          className="shrink-0 font-medium text-accent hover:underline"
          onClick={() => {
            toast.undo?.();
            showInboxToast(null);
          }}
        >
          Undo
        </button>
      )}
    </motion.div>
  );
}

/** A title short enough for a notice. */
const quoted = (title: string) => `“${title.length > 40 ? `${title.slice(0, 39)}…` : title}”`;

/** T3's delete confirmation, and what roll keeps. */
export const deleteConfirm = (t: Thread) =>
  `Delete ${quoted(t.title)}? Its conversation is cleared for good.${t.worktree ? " Its branch stays, and so does its worktree if it has uncommitted changes." : ""}`;

/**
 * Settle, un-settle, snooze, wake, archive, unarchive, restore and delete a thread, each with T3's
 * undo notice where there's something to undo.
 */
export function useInboxActions() {
  const { client, readOnly } = useAgents();

  const send = useCallback(
    async (machine: MachineId, command: Command) => {
      try {
        await client.run(machine, command);
        return true;
      } catch (e) {
        const text = e instanceof Error ? e.message : String(e);
        // The relay's "the machine isn't connected" by the machine's name.
        const name = client.data.machines.get(machine)?.value.name;
        showInboxToast({ text: /isn't connected|machine_offline/.test(text) && name ? `${name} is offline: try again once it's back` : text, error: true });
        return false;
      }
    },
    [client],
  );
  const machineOf = useCallback((t: Thread) => client.data.threads.get(t.id)?.machine, [client]);

  /** Settle; when it's the open conversation, go on to the next thread (T3's settle and advance). */
  const settle = useCallback(
    async (t: Thread) => {
      const m = machineOf(t);
      if (!m || readOnly) return;
      // From ⌘K or a key, where nothing showed it disabled: say why instead.
      const why = cantPark(t, "settle", client.data.machines.get(m)?.value);
      if (why) return showInboxToast({ text: `Can't settle ${quoted(t.title)}: ${why[0].toLowerCase()}${why.slice(1)}`, error: true });
      const view = agentsSurface.get().view;
      const open = view.kind === "thread" && view.thread === t.id;
      // Planned before: the settled thread leaves the order.
      const next = open ? nextAfter(inbox(client.data, Date.now()), t.id) : null;
      if (!(await send(m, { type: "thread.settle", thread: t.id }))) return;
      if (open) setAgentsView(next ? { kind: "thread", thread: next } : agentsSurface.get().page);
      // Undo puts the inbox back as it was (under the project's auto-settle rules again), not "kept active by hand".
      const restore = { settle: t.inbox.settle, snooze: t.inbox.snooze };
      showInboxToast({ text: `Settled ${quoted(t.title)}`, undo: () => void send(m, { type: "thread.unsettle", thread: t.id, restore }) });
    },
    [client, machineOf, readOnly, send],
  );
  // Every inbox move says what it did, with its undo (Wake and Un-settle said nothing).
  const unsettle = useCallback(
    async (t: Thread) => {
      const m = machineOf(t);
      if (!m || readOnly) return;
      if (await send(m, { type: "thread.unsettle", thread: t.id })) showInboxToast({ text: `Un-settled ${quoted(t.title)}`, undo: () => void send(m, { type: "thread.settle", thread: t.id }) });
    },
    [machineOf, readOnly, send],
  );
  const snooze = useCallback(
    async (t: Thread, until: number) => {
      const m = machineOf(t);
      if (!m || readOnly) return;
      if (await send(m, { type: "thread.snooze", thread: t.id, until })) {
        showInboxToast({ text: `Snoozed ${quoted(t.title)} until ${new Date(until).toLocaleString(undefined, { weekday: "short", hour: "2-digit", minute: "2-digit" })}`, undo: () => void send(m, { type: "thread.unsnooze", thread: t.id }) });
      }
    },
    [machineOf, readOnly, send],
  );
  const wake = useCallback(
    async (t: Thread) => {
      const m = machineOf(t);
      if (!m || readOnly) return;
      const until = t.inbox.snooze?.until;
      if (!(await send(m, { type: "thread.unsnooze", thread: t.id }))) return;
      showInboxToast({ text: `Woken ${quoted(t.title)}`, undo: until && until > Date.now() ? () => void send(m, { type: "thread.snooze", thread: t.id, until }) : undefined });
    },
    [machineOf, readOnly, send],
  );
  const autoSettle = useCallback(
    async (t: Thread, enabled: boolean) => {
      const m = machineOf(t);
      if (m && !readOnly) await send(m, { type: "thread.auto_settle", thread: t.id, enabled });
    },
    [machineOf, readOnly, send],
  );

  /** Archive (T3's, with its undo); the open conversation goes back to the canvas. */
  const archive = useCallback(
    async (t: Thread) => {
      const m = machineOf(t);
      if (!m || readOnly) return;
      if (!(await send(m, { type: "thread.archive", thread: t.id }))) return;
      const view = agentsSurface.get().view;
      if (view.kind === "thread" && view.thread === t.id) closeAgentsView();
      showInboxToast({ text: `Archived ${quoted(t.title)}`, undo: () => void send(m, { type: "thread.unarchive", thread: t.id }) });
    },
    [machineOf, readOnly, send],
  );
  /**
   * Back off its shelf in one click (un-settle, wake or unarchive), with an undo that puts it back
   * (a snooze only while its time is still ahead).
   */
  const restore = useCallback(
    async (t: Thread) => {
      const m = machineOf(t);
      const r = restoreOf(shelfOf(t, Date.now()));
      if (!m || readOnly || !r) return;
      if (!(await send(m, { type: r.command, thread: t.id }))) return;
      const until = t.inbox.snooze?.until;
      const undo =
        r.undo === "thread.snooze"
          ? until && until > Date.now()
            ? () => void send(m, { type: "thread.snooze", thread: t.id, until })
            : undefined
          : () => void send(m, { type: r.undo as "thread.settle" | "thread.archive", thread: t.id });
      showInboxToast({ text: `${r.done} ${quoted(t.title)}`, undo });
    },
    [machineOf, readOnly, send],
  );
  /** Delete for good (the caller confirms, T3's dialog); nothing to undo. */
  const remove = useCallback(
    async (t: Thread) => {
      const m = machineOf(t);
      if (!m || readOnly) return;
      if (!(await send(m, { type: "thread.delete", thread: t.id }))) return;
      const view = agentsSurface.get().view;
      if (view.kind === "thread" && view.thread === t.id) closeAgentsView();
      showInboxToast({ text: `Deleted ${quoted(t.title)}` });
    },
    [machineOf, readOnly, send],
  );
  // Why it can't be settled or snoozed now, its machine included (offline: it would only fail).
  const cant = useCallback(
    (t: Thread, what: "settle" | "snooze") => {
      const m = client.data.threads.get(t.id)?.machine;
      return cantPark(t, what, m ? client.data.machines.get(m)?.value : undefined);
    },
    [client],
  );
  return useMemo(() => ({ settle, unsettle, snooze, wake, autoSettle, archive, restore, remove, cant, readOnly: !!readOnly }), [settle, unsettle, snooze, wake, autoSettle, archive, restore, remove, cant, readOnly]);
}

/**
 * The conversation menu's inbox items (settle or un-settle, snooze or wake) and what they open:
 * spread `items` into the menu and render `extra`.
 */
export function useInboxMenu(thread: Thread): { items: MenuEntry[]; extra: ReactNode } {
  const actions = useInboxActions();
  const [snoozing, setSnoozing] = useState(false);
  const snooze = useKept(snoozing);
  if (actions.readOnly) return { items: [], extra: null };
  const settled = thread.inbox.settle?.state === "settled";
  const snoozed = thread.inbox.snooze !== null;
  const items: MenuEntry[] = [
    settled
      ? { label: "Un-settle", icon: <Undo2 />, onSelect: () => void actions.unsettle(thread) }
      : { label: "Settle", icon: <Check />, disabled: !!actions.cant(thread, "settle"), onSelect: () => void actions.settle(thread) },
    snoozed
      ? { label: "Wake now", icon: <AlarmClockOff />, onSelect: () => void actions.wake(thread) }
      : { label: "Snooze…", icon: <AlarmClock />, disabled: !!actions.cant(thread, "snooze"), onSelect: () => setSnoozing(true) },
    thread.archived_at !== null
      ? { label: "Unarchive", icon: <ArchiveRestore />, onSelect: () => void actions.restore(thread) }
      : { label: "Archive", icon: <Archive />, disabled: thread.status === "running" || thread.status === "starting", onSelect: () => void actions.archive(thread) },
  ];
  const extra = snooze.value && <SnoozeDialog key={snooze.key} open={snooze.open} onExited={snooze.onExited} presets onClose={() => setSnoozing(false)} onSnooze={(until) => void actions.snooze(thread, until)} />;
  return { items, extra };
}

/**
 * T3's status line above the composer for a thread off the inbox ("Settled 3d ago" with
 * Un-settle, `useThreadLifecycle.tsx`), for a snoozed or archived one too, and roll's note when
 * cleanup removed its worktree (the next message puts it back). `null` for an ordinary thread.
 */
export function ShelfStrip({ thread, now = Date.now() }: { thread: Thread; now?: number }) {
  const actions = useInboxActions();
  const shelf = shelfOf(thread, now);
  const r = restoreOf(shelf);
  const cleaned = thread.worktree?.removed_at ? thread.worktree : null;
  if (!r && !cleaned) return null;
  const by = thread.inbox.settle?.state === "settled" ? thread.inbox.settle.by : null;
  const text =
    shelf === "archived"
      ? `Archived ${shortAgo(thread.archived_at!, now)} ago`
      : shelf === "snoozed"
        ? `Snoozed until ${new Date(thread.inbox.snooze!.until).toLocaleString(undefined, { weekday: "short", hour: "2-digit", minute: "2-digit" })}`
        : shelf === "settled"
          ? `Settled ${shortAgo(thread.inbox.settle!.at, now)} ago${by === "inactivity" ? " after a quiet spell" : by === "landed" ? " when its pull request landed" : by === "closed" ? " when its pull request closed" : ""}`
          : null;
  const icon = shelf === "archived" ? <Archive /> : shelf === "snoozed" ? <AlarmClock /> : <Check />;
  return (
    <div role="status" aria-label="Where this thread is" className="mb-2 space-y-1 text-[12px] text-subtle">
      {text && r && (
        <div className="flex items-center gap-2 rounded-lg border border-line bg-panel/60 py-1.5 pr-1.5 pl-2.5 [&>svg]:size-3.5 [&>svg]:shrink-0">
          {icon}
          <span className="min-w-0 flex-1 truncate">
            {text}
            {shelf !== "archived" && <span className="text-subtle/80"> · a message brings it back</span>}
          </span>
          {!actions.readOnly && (
            <button type="button" onClick={() => void actions.restore(thread)} className="shrink-0 rounded-md px-2 py-0.5 font-medium text-fg transition hover:bg-panel-2">
              {r.label}
            </button>
          )}
        </div>
      )}
      {cleaned && (
        <p className="flex items-center gap-1.5 px-1" title={cleaned.path}>
          <Eraser className="size-3 shrink-0" strokeWidth={1.5} />
          <span className="min-w-0 truncate">
            Worktree cleaned up · <span className="font-mono">{cleaned.branch}</span> keeps its commits; your next message puts it back
          </span>
        </p>
      )}
    </div>
  );
}

// ── the sidebar ──

/**
 * The sidebar, and what works while it's hidden too: the shortcuts, and telling the daemon a
 * conversation was seen (`thread.visit`: when it opens, and when one of its runs ends while open).
 */
/** Memoised: the surface renders for things beside it too (a filter key, a panel). */
export const ThreadsSidebar = memo(ThreadsSidebarBody);

function ThreadsSidebarBody({
  data,
  open,
  setOpen,
  phone,
  openThread,
  only = null,
  onShowAll,
  onAddMachine,
  inline = false,
  below,
  here,
}: {
  /** The project the canvas shows alone. */
  here?: string;
  /** In the dashboard, whose own sidebar holds the list (`agents-space.ts`): no sheet of its own. */
  inline?: boolean;
  /** Under the projects there: the machines. */
  below?: ReactNode;
  data: AgentsData;
  open: boolean;
  setOpen: (open: boolean) => void;
  phone: boolean;
  openThread: string | null;
  /** "Focus on this project only": just its group. */
  only?: string | null;
  onShowAll?: () => void;
  /** The empty sidebar's next step when no machine can take a project. */
  onAddMachine?: () => void;
}) {
  const { client, startNew, readOnly, focusProject } = useAgents();
  const actions = useInboxActions();
  const settled = useAfterFirstFrame();
  const [now, setNow] = useState(() => Date.now());
  // Snoozes count down and "3h" moves on.
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), 30_000);
    return () => clearInterval(t);
  }, []);
  const everyGroup = useMemo(() => inbox(data, now), [data, now]);
  const groups = useMemo(() => {
    if (only) return everyGroup.filter((g) => g.project.id === only);
    // Little room in the dashboard's sidebar: the projects something goes on in come first.
    return inline ? [...everyGroup.filter((g) => g.active.length), ...everyGroup.filter((g) => !g.active.length)] : everyGroup;
  }, [everyGroup, only, inline]);
  const onlyProject = only ? data.projects.get(only)?.value : undefined;

  // Seen: the open conversation, again when a run of it ends while it's open.
  const shown = openThread ? data.threads.get(openThread) : undefined;
  const lastEnded = useMemo(() => (openThread ? runsOf(data, openThread).reduce((at, r) => Math.max(at, r.completed_at ?? 0), 0) : 0), [data, openThread]);
  const sent = useRef("");
  // An offline machine would only answer 503: it's told once it's back.
  const machineRecord = shown ? data.machines.get(shown.machine)?.value : undefined;
  const online = !!machineRecord && reachable(machineRecord);
  useEffect(() => {
    if (!shown || readOnly || !online) return;
    const t = shown.value;
    const key = `${t.id}:${lastEnded}:${t.inbox.woke_at ?? 0}`;
    if (sent.current.startsWith(`${t.id}:`) && sent.current === key) return;
    const fresh = !sent.current.startsWith(`${t.id}:`);
    const seen = t.inbox.visited_at ?? 0;
    sent.current = key;
    if (fresh || seen < lastEnded || seen < (t.inbox.woke_at ?? 0)) client.run(shown.machine, { type: "thread.visit", thread: t.id }).catch(() => {});
  }, [client, shown, lastEnded, readOnly, online]);

  // ⌘⇧S settles the open thread and advances (un-settles a settled one); ⌘B shows or hides this.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (!(e.metaKey || e.ctrlKey) || e.altKey || e.defaultPrevented) return;
      if ((e.target as HTMLElement | null)?.closest?.(".xterm")) return;
      const key = e.key.toLowerCase();
      if (e.shiftKey && key === "s") {
        const view = agentsSurface.get().view;
        const t = view.kind === "thread" ? client.data.threads.get(view.thread)?.value : undefined;
        if (!t) return;
        e.preventDefault();
        void (t.inbox.settle?.state === "settled" ? actions.unsettle(t) : actions.settle(t));
      } else if (!inline && !e.shiftKey && key === "b") {
        e.preventDefault();
        setOpen(!open);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [client, actions, inline, open, setOpen]);

  const [collapsed, setCollapsed] = useState<Set<string>>(() => new Set());
  useEffect(() => {
    try {
      setCollapsed(new Set(JSON.parse(stored(COLLAPSED_KEY) ?? "[]") as string[]));
    } catch {
      // Nothing remembered.
    }
  }, []);
  // Stable callbacks: the project groups are memoised (opening and closing rendered every group).
  const toggleProject = useCallback(
    (id: string) =>
      setCollapsed((c) => {
        const next = new Set(c);
        if (!next.delete(id)) next.add(id);
        store(COLLAPSED_KEY, JSON.stringify([...next]));
        return next;
      }),
    [],
  );
  const [shelves, setShelves] = useState<Record<Parked, boolean>>({ snoozed: false, settled: false, archived: false });
  useEffect(
    () => setShelves({ snoozed: stored(SHELF_KEY("snoozed")) === "1", settled: stored(SHELF_KEY("settled")) === "1", archived: stored(SHELF_KEY("archived")) === "1" }),
    [],
  );
  const toggleShelf = useCallback(
    (shelf: Parked) =>
      setShelves((s) => {
        store(SHELF_KEY(shelf), s[shelf] ? "0" : "1");
        return { ...s, [shelf]: !s[shelf] };
      }),
    [],
  );
  const newIn = useMemo(() => (startNew && !readOnly ? (project: string) => startNew(project) : undefined), [startNew, readOnly]);

  // Stable, so the rows (memoised: 200 of them) don't render again when the sidebar does.
  const pick = useCallback(
    (thread: string) => {
      setAgentsView({ kind: "thread", thread });
      if (phone) setOpen(false);
    },
    [phone, setOpen],
  );
  const active = groups.reduce((n, g) => n + g.active.length, 0);
  // The rows stay mounted once the sidebar first opened (T3's sidebar stays mounted too): they live
  // in a list element of their own, which the sheet takes in while it shows. Mounting and unmounting
  // 200 rows was most of every ⌘B (~300 ms). Made after hydration (the server has no document).
  const [list, setList] = useState<HTMLElement | null>(null);
  useEffect(() => {
    const nav = document.createElement("nav");
    nav.className = "min-h-0 flex-1 overflow-y-auto px-1.5 pb-4";
    nav.setAttribute("aria-label", "Projects");
    setList(nav);
  }, []);
  const { slot } = useSpace();
  const closeDrawer = useContext(CloseShellMenu);
  const [threads, foldThreads] = useFolded("space-projects");
  const [kept, setKept] = useState(open);
  if (open && !kept) setKept(true);
  // The first opening shows the first rows with the key press and fills in the rest in a transition
  // (React renders it in slices).
  const [filled, setFilled] = useState(false);
  useEffect(() => {
    if ((open || inline) && !filled) startTransition(() => setFilled(true));
  }, [open, inline, filled]);
  let left = filled ? Infinity : FIRST_ROWS;

  const projects = (
    <>
      {onlyProject && (
        <p className="mt-1 flex h-7 items-center gap-1.5 rounded-md border border-line-2 bg-panel-2 pr-0.5 pl-2 text-[12px] inset-shadow-highlight" role="status">
          <span className="min-w-0 flex-1 truncate text-muted">
            Only <span className="text-fg">{onlyProject.name}</span>
          </span>
          {onShowAll && (
            <button type="button" onClick={onShowAll} title="Show every project (Esc)" aria-label={`Show every project, not only ${onlyProject.name}`} className="grid size-6 shrink-0 place-items-center rounded text-subtle hover:bg-fg/[0.06] hover:text-fg">
              <X className="size-3" />
            </button>
          )}
        </p>
      )}
      {groups.length === 0 && (!inline || data.machines.size > 0) && <EmptySidebar data={data} readOnly={readOnly} onAddMachine={onAddMachine} />}
      <ul aria-label="Projects">
        {groups.map((g) => {
          const limit = left;
          left -= g.active.length;
          return (
            <ProjectGroup
              key={g.project.id}
              limit={Math.max(0, limit)}
              group={g}
              machine={data.machines.get(g.machine)?.value}
              tight={inline}
              here={g.project.id === here}
              onOnly={inline ? focusProject : undefined}
              collapsed={collapsed.has(g.project.id)}
              onToggle={toggleProject}
              shelves={shelves}
              onShelf={toggleShelf}
              openThread={openThread}
              onPick={pick}
              onNew={newIn}
              now={now}
              actions={actions}
            />
          );
        })}
      </ul>
    </>
  );
  if (inline)
    return (
      <>
        <InboxToast />
        {slot &&
          createPortal(
            // The drawer's own clicks don't reach here: what's drawn into it is this page's.
            <div onClick={(e) => (e.target as Element).closest("[data-goes]") && closeDrawer()}>
              {data.machines.size > 0 && (
                <section aria-label="Projects">
                  <SectionHead title="Projects" open={threads} onToggle={foldThreads}>
                    {startNew && !readOnly && data.projects.size > 0 && (
                      <button type="button" data-goes="" onClick={() => startNew()} aria-label="New agent" title="New agent" className="mr-2 grid size-5 place-items-center rounded-md text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg">
                        <Plus className="size-3.5" />
                      </button>
                    )}
                  </SectionHead>
                  {threads && <nav aria-label="Threads by project">{projects}</nav>}
                </section>
              )}
              {below}
            </div>,
            slot,
          )}
      </>
    );

  return (
    <>
      <InboxToast />
      {/* Slides in and out with the canvas moving over in step (edge-sheet.tsx); not on the frame it opens because it was left open. */}
      <AnimatePresence initial={false}>
        {open && (
        <EdgeSheet key="threads" label="Threads" width={268} phone={phone} instant={!settled} className="bg-bg">
          <div className="flex h-10 shrink-0 items-center gap-2 pr-1.5 pl-3">
            <h3 className="text-[12.5px] font-[590] tracking-[-0.01em]">Threads</h3>
            <span className="font-mono text-[11px] text-subtle">{active}</span>
            <span className="ml-auto flex items-center">
              {startNew && !readOnly && (
                <button type="button" onClick={() => startNew()} title="New agent" aria-label="New agent" className="grid size-7 place-items-center rounded-md text-subtle transition hover:bg-panel-2 hover:text-fg">
                  <Plus className="size-4" strokeWidth={1.5} />
                </button>
              )}
              <button type="button" onClick={() => setOpen(false)} title="Hide threads (⌘B)" aria-label="Hide threads" className="grid size-7 place-items-center rounded-md text-subtle transition hover:bg-panel-2 hover:text-fg">
                {phone ? <X className="size-4" strokeWidth={1.5} /> : <PanelLeftClose className="size-4" strokeWidth={1.5} />}
              </button>
            </span>
          </div>
          <Attach node={list} />
        </EdgeSheet>
        )}
      </AnimatePresence>
      {kept && list && createPortal(projects, list)}
    </>
  );
}

/**
 * Puts `node` (kept by its owner) inside this spot while it's mounted, and takes it out after. A
 * node out of the document loses its scroll place: it's kept and put back.
 */
function Attach({ node }: { node: HTMLElement | null }) {
  const host = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const h = host.current;
    if (!h || !node) return;
    h.appendChild(node);
    node.scrollTop = Number(node.dataset.scroll ?? 0);
    return () => {
      node.dataset.scroll = String(node.scrollTop);
      if (node.parentNode === h) h.removeChild(node);
    };
  }, [node]);
  return <div ref={host} className="contents" />;
}

type Actions = ReturnType<typeof useInboxActions>;

const ProjectGroup = memo(ProjectGroupBody);

function ProjectGroupBody({
  here,
  onOnly,
  limit,
  group,
  machine,
  tight,
  collapsed,
  onToggle,
  shelves,
  onShelf,
  openThread,
  onPick,
  onNew,
  now,
  actions,
}: {
  /** The canvas shows it alone. */
  here?: boolean;
  /** Its name shows it alone on the canvas (its chevron folds it). Unset: the name folds it. */
  onOnly?: (project: string) => void;
  /** Little width (the dashboard's sidebar): the machine is its icon. */
  tight?: boolean;
  /** How many active rows to show yet (the sidebar fills in the rest just after opening). */
  limit: number;
  group: ProjectInbox;
  machine: Machine | undefined;
  collapsed: boolean;
  onToggle: (project: string) => void;
  shelves: Record<Parked, boolean>;
  onShelf: (shelf: Parked) => void;
  openThread: string | null;
  onPick: (thread: string) => void;
  onNew?: (project: string) => void;
  now: number;
  actions: Actions;
}) {
  const [settledShown, setSettledShown] = useState(SETTLED_FIRST);
  const list = useRef<HTMLUListElement>(null);
  useFlip(list);
  // Rows filled in after opening were there all along: they just show, not fold open.
  const shown = useRef(limit);
  useEffect(() => {
    shown.current = limit;
  }, [limit]);
  const row = (r: InboxRow, i = -1) => <ThreadRow key={r.thread.id} row={r} arrive={i < shown.current || limit <= shown.current} selected={r.thread.id === openThread} onPick={onPick} now={now} actions={actions} />;
  const isOpen = (r: InboxRow) => r.thread.id === openThread;
  const hidden = group.settled.length - settledShown;
  return (
    <li className={tight ? "mt-1 first:mt-0" : "mt-2"} aria-label={group.project.name}>
      <div className={`group/p flex h-7 items-center gap-1.5 rounded-md pr-1 pl-1.5 text-subtle ${onOnly ? (here ? "bg-fg/[0.06]" : "transition-colors hover:bg-fg/[0.03]") : ""}`}>
        {onOnly ? (
          <>
            <button type="button" data-goes="" onClick={() => onOnly(group.project.id)} aria-current={here ? "page" : undefined} title={`Only ${group.project.name} on the canvas`} className={`flex h-full min-w-0 items-center gap-1.5 text-left text-[12px] font-medium ${here ? "text-fg" : "text-muted hover:text-fg"}`}>
              <ProjectIcon project={group.project} className="size-4" />
              <span className="truncate">{group.project.name}</span>
              {group.project.clone_status && <span className="shrink-0 text-[11px] font-normal text-subtle">{cloneLabel(group.project.clone_status)}</span>}
            </button>
            <button type="button" onClick={() => onToggle(group.project.id)} aria-expanded={!collapsed} aria-label={`${collapsed ? "Show" : "Hide"} ${group.project.name}`} className="flex h-full min-w-5 flex-1 items-center hover:text-fg">
              {collapsed ? <ChevronRight className="size-3 shrink-0" /> : <ChevronDown className="size-3 shrink-0 opacity-0 group-hover/p:opacity-100 group-focus-within/p:opacity-100" />}
            </button>
          </>
        ) : (
        <button type="button" onClick={() => onToggle(group.project.id)} aria-expanded={!collapsed} className="flex min-w-0 flex-1 items-center gap-1.5 text-left hover:text-fg" aria-label={`${collapsed ? "Show" : "Hide"} ${group.project.name}`}>
          <ProjectIcon project={group.project} className="size-4" />
          <span className="truncate text-[12px] font-medium text-muted">{group.project.name}</span>
          {group.project.clone_status && <span className="shrink-0 text-[11px]">{cloneLabel(group.project.clone_status)}</span>}
          {collapsed ? <ChevronRight className="size-3 shrink-0" /> : <ChevronDown className="size-3 shrink-0 opacity-0 group-hover/p:opacity-100" />}
        </button>
        )}
        {machine && <MachineChip machine={machine} tight={tight} />}
        <span className={tight ? "hidden shrink-0 group-focus-within/p:flex group-hover/p:flex has-data-popup-open:flex [@media(hover:none)]:flex" : "contents"}>
        {onNew && !group.project.clone_status && (
          <button type="button" onClick={() => onNew(group.project.id)} title={`New agent in ${group.project.name}`} aria-label={`New agent in ${group.project.name}`} className="grid size-6 place-items-center rounded-md opacity-0 transition group-hover/p:opacity-100 hover:bg-panel-2 hover:text-fg focus-visible:opacity-100 [@media(hover:none)]:opacity-100">
            <Plus className="size-3.5" strokeWidth={1.5} />
          </button>
        )}
        <ProjectMenu project={group.project} />
        </span>
      </div>
      {/* A project folds open and shut; its rows fold in and out as they're settled, snoozed or
          woken, and slide from shelf to shelf (list-motion.ts): one list, keyed by thread. */}
      <Collapse open={!collapsed}>
        <ul ref={list} aria-label={`${group.project.name} threads`} className="mt-0.5 space-y-px">
          <AnimatePresence initial={false}>
            {[
              ...group.active.slice(0, limit).map((r, i) => row(r, i)),
              !tight && group.active.length === 0 && group.snoozed.length + group.settled.length + group.archived.length === 0 && (
                <FoldLi key="empty" className="py-1 pl-8 text-[12px] text-subtle">
                  No threads
                </FoldLi>
              ),
              group.snoozed.length > 0 && <ShelfHeader key="h:snoozed" label="Snoozed" count={group.snoozed.length} open={shelves.snoozed} onToggle={() => onShelf("snoozed")} />,
              ...(group.snoozed.length > 0 ? (shelves.snoozed ? group.snoozed : group.snoozed.filter(isOpen)).map(row) : []),
              group.settled.length > 0 && <ShelfHeader key="h:settled" label="Settled" count={group.settled.length} open={shelves.settled} onToggle={() => onShelf("settled")} />,
              ...(group.settled.length > 0 ? (shelves.settled ? group.settled.slice(0, settledShown) : group.settled.filter(isOpen)).map(row) : []),
              group.settled.length > 0 && shelves.settled && hidden > 0 && (
                <FoldLi key="more">
                  <button type="button" onClick={() => setSettledShown((n) => n + SETTLED_PAGE)} className="ml-7 rounded-md px-1.5 py-1 text-[12px] text-subtle transition hover:bg-panel-2 hover:text-fg">
                    Show {Math.min(hidden, SETTLED_PAGE)} more
                  </button>
                </FoldLi>
              ),
              group.archived.length > 0 && <ShelfHeader key="h:archived" label="Archived" count={group.archived.length} open={shelves.archived} onToggle={() => onShelf("archived")} />,
              ...(group.archived.length > 0 ? (shelves.archived ? group.archived : group.archived.filter(isOpen)).map(row) : []),
            ].filter(Boolean)}
          </AnimatePresence>
        </ul>
      </Collapse>
    </li>
  );
}

/** A list item that folds in and out with the rows around it. */
function FoldLi({ className, children }: { className?: string; children: ReactNode }) {
  const { ref, leaving } = useFold<HTMLLIElement>();
  return (
    <li ref={ref} inert={leaving} className={className}>
      {children}
    </li>
  );
}

/** A project's actions (the same as on its card), on its group's header. */
function ProjectMenu({ project }: { project: Project }) {
  const items = useProjectActions(project);
  return <ActionsMenu label={`${project.name} actions`} align="start" className="opacity-0 transition-opacity group-hover/p:opacity-100 has-focus-visible:opacity-100 has-data-popup-open:opacity-100 [@media(hover:none)]:opacity-100 [&>button]:size-6" trigger={<MoreHorizontal className="size-3.5" strokeWidth={1.5} />} items={items} />;
}

/** The machine a project's on, on its group's header: its actions (the same as on its card). */
function MachineChip({ machine, tight }: { machine: Machine; tight?: boolean }) {
  const items = useMachineActions(machine);
  return (
    <ActionsMenu
      label={tight ? `On ${machine.name}: actions` : `${machine.name} actions`}
      align="start"
      className={tight ? "shrink-0" : "min-w-0 shrink"}
      triggerClassName="flex h-5 min-w-0 items-center gap-1 rounded px-1 text-[11px] text-subtle hover:bg-fg/[0.06]"
      trigger={
        <>
          <MachineIcon machine={machine} className="size-3" />
          {!tight && <span className="truncate">{machine.name}</span>}
        </>
      }
      items={items}
    />
  );
}

function ShelfHeader({ label, count, open, onToggle }: { label: string; count: number; open: boolean; onToggle: () => void }) {
  const fold = useFold<HTMLLIElement>();
  return (
    <li ref={fold.ref} data-flip={`h:${label}`} inert={fold.leaving}>
      <button type="button" onClick={onToggle} aria-expanded={open} className="mt-1 flex h-7 w-full items-center gap-1.5 rounded-md pr-2 pl-2.5 text-left text-[11.5px] text-subtle transition hover:bg-panel-2/60 hover:text-muted">
        {open ? <ChevronDown className="size-3" /> : <ChevronRight className="size-3" />}
        <span className="font-medium">{label}</span>
        <span className="font-mono text-[10.5px]">{count}</span>
      </button>
    </li>
  );
}

const STATUS_DOT: Record<RowStatus, string> = {
  offline: "bg-subtle",
  working: "bg-accent pulse-dot",
  waiting: "bg-accent",
  failed: "bg-danger",
  woke: "bg-fg",
  done: "bg-ok",
};

type RowProps = { row: InboxRow; selected: boolean; onPick: (thread: string) => void; now: number; actions: Actions; arrive?: boolean };

/**
 * A row renders again only when what it shows changed: `inbox()` makes new row objects on every
 * record of the stream, and with 200 threads rendering them all was most of opening the sidebar.
 */
const ThreadRow = memo(
  ThreadRowBody,
  (a: RowProps, b: RowProps) =>
    a.row.thread === b.row.thread && a.row.shelf === b.row.shelf && a.row.status === b.row.status && a.row.at === b.row.at && a.selected === b.selected && a.onPick === b.onPick && a.now === b.now && a.actions === b.actions,
);

function ThreadRowBody({ row, selected, onPick, now, actions, arrive = true }: RowProps) {
  const t = row.thread;
  const menu = useThreadMenuOpen(t.id);
  const fold = useFold<HTMLLIElement>(arrive);
  const quiet = row.status === null || row.shelf !== "active";
  const pill = row.status === "waiting" || row.status === "failed" || row.status === "woke" ? row.status : null;
  const meta =
    row.shelf === "snoozed" ? (
      <span className="flex items-center gap-1" title={`Wakes ${new Date(row.at).toLocaleString()}`}>
        <AlarmClock className="size-3" strokeWidth={1.5} />
        {snoozeLeft(row.at, now)}
      </span>
    ) : (
      shortAgo(row.at, now)
    );
  const quick =
    row.shelf === "archived"
      ? { label: "Unarchive thread", icon: <ArchiveRestore className="size-3.5" strokeWidth={1.5} />, run: () => actions.restore(t), disabled: false }
      : row.shelf === "settled"
        ? { label: "Un-settle thread", icon: <Undo2 className="size-3.5" strokeWidth={1.5} />, run: () => actions.unsettle(t), disabled: false }
        : row.shelf === "snoozed"
          ? { label: "Wake thread now", icon: <AlarmClockOff className="size-3.5" strokeWidth={1.5} />, run: () => actions.wake(t), disabled: false }
          : { label: "Settle thread", icon: <Check className="size-3.5" strokeWidth={1.5} />, run: () => actions.settle(t), disabled: !!actions.cant(t, "settle") };
  // Picked for a bulk action (⌘/Shift-click, x): shared with the list, the board and the canvas.
  const picked = useSelected(t.id);
  return (
    <li
      ref={fold.ref}
      data-row
      data-flip={t.id}
      data-thread={t.id}
      aria-selected={picked || undefined}
      inert={fold.leaving}
      onContextMenu={(e) => onThreadContextMenu(e, t.id)}
      className={`group/r relative flex h-[30px] items-center [contain-intrinsic-size:auto_30px] [content-visibility:auto] pointer-coarse:h-10 pointer-coarse:[contain-intrinsic-size:auto_40px] rounded-md transition-colors duration-150 ${picked ? "bg-accent/[0.1] text-fg" : selected ? "bg-fg/[0.07] text-fg inset-shadow-highlight" : "hover:bg-fg/[0.04]"} ${menu ? "bg-fg/[0.04]" : ""}`}
    >
      <button
        type="button"
        onClick={(e) => {
          // In the order the sidebar shows them, for a Shift-click's range.
          const nav = e.currentTarget.closest("nav");
          const order = () => [...(nav?.querySelectorAll<HTMLElement>("[data-row][data-flip]") ?? [])].map((el) => el.dataset.flip!);
          if (!selectFromClick(e, t.id, order)) onPick(t.id);
        }}
        aria-current={selected ? "true" : undefined}
        className="flex h-full min-w-0 flex-1 items-center gap-2 rounded-md pr-1 pl-2.5 text-left outline-none focus-visible:ring-1 focus-visible:ring-accent/60 focus-visible:ring-inset"
        title={t.title}
      >
        <span className="grid size-3 shrink-0 place-items-center">
          {row.status === "woke" ? (
            <AlarmClock className="size-3 text-fg" strokeWidth={1.75} aria-hidden />
          ) : (
            <span aria-hidden className={`size-1.5 rounded-full ${row.status ? STATUS_DOT[row.status] : "bg-line-2"}`} />
          )}
        </span>
        <span className={`min-w-0 flex-1 truncate text-[13px] tracking-[-0.005em] ${selected ? "font-[510] text-fg" : quiet ? "text-muted" : "text-soft"}`}>{t.title}</span>
        {row.status && <span className="sr-only">{rowStatusLabel[row.status]}</span>}
      </button>
      <span className={`flex shrink-0 items-center gap-1 pr-2 font-mono text-[10.5px] text-subtle ${actions.readOnly ? "" : "group-hover/r:hidden group-has-[[data-row-actions]:focus-within]/r:hidden"} ${menu ? "hidden" : ""}`}>
        {pill && (
          <span className={`rounded-full px-1.5 py-px font-sans text-[10.5px] ${pill === "failed" ? "bg-danger/12 text-danger" : pill === "waiting" ? "bg-accent/15 text-accent" : "bg-fg/[0.06] text-muted"}`}>
            {rowStatusLabel[pill]}
          </span>
        )}
        {!pill && meta}
      </span>
      {!actions.readOnly && (
        <span
          data-row-actions
          className={`flex shrink-0 items-center pointer-coarse:gap-1.5 ${menu ? "pr-1" : "w-0 overflow-hidden opacity-0 group-hover/r:w-auto group-hover/r:overflow-visible group-hover/r:pr-1 group-hover/r:opacity-100 focus-within:w-auto focus-within:overflow-visible focus-within:pr-1 focus-within:opacity-100 [@media(hover:none)]:w-auto [@media(hover:none)]:pr-1 [@media(hover:none)]:opacity-100"}`}
        >
          <Tip label={quick.label}>
            <button type="button" aria-label={quick.label} disabled={quick.disabled} onClick={() => void quick.run()} className="grid size-6 place-items-center rounded-md text-subtle transition hover:bg-panel hover:text-fg pointer-coarse:size-9 disabled:opacity-30">
              {quick.icon}
            </button>
          </Tip>
          {/* The thread's menu, the same as its card's and its list row's (thread-menu.tsx). */}
          <ThreadMenuButton thread={t.id} className="size-6 text-subtle hover:bg-panel hover:text-fg pointer-coarse:size-9" />
        </span>
      )}
    </li>
  );
}

// ── custom snooze ──

const UNITS: { id: SnoozeUnit; label: string }[] = [
  { id: "minutes", label: "Minutes" },
  { id: "hours", label: "Hours" },
  { id: "days", label: "Days" },
];

/** A local `datetime-local` value. */
function localInput(ms: number): string {
  const d = new Date(ms - new Date(ms).getTimezoneOffset() * 60_000);
  return d.toISOString().slice(0, 16);
}

/**
 * T3's custom snooze: a date and time, or a duration. `presets` lists T3's presets above it (the
 * conversation's menu has no submenu for them).
 */
export function SnoozeDialog({
  onSnooze,
  onClose,
  presets = false,
  open = true,
  onExited,
}: {
  onSnooze: (until: number) => void;
  onClose: () => void;
  presets?: boolean;
  /** False while it plays its way out (`useKept`). */
  open?: boolean;
  onExited?: () => void;
}) {
  const [mode, setMode] = useState<"date" | "duration">("date");
  const [date, setDate] = useState(() => localInput(Date.now() + 3_600_000));
  const [amount, setAmount] = useState("2");
  const [unit, setUnit] = useState<SnoozeUnit>("hours");
  const [error, setError] = useState<string | null>(null);
  const formId = useId();
  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.stopPropagation();
      onClose();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [open, onClose]);
  const done = (until: number) => {
    onSnooze(until);
    onClose();
  };
  const submit = (e: React.FormEvent) => {
    e.preventDefault();
    const now = Date.now();
    if (mode === "date") {
      const at = new Date(date).getTime();
      if (!Number.isFinite(at) || at <= now) return setError("Choose a valid date and time in the future.");
      return done(at);
    }
    const until = snoozeFor(Number(amount), unit, now);
    if (until === null) return setError("Enter a positive duration.");
    done(until);
  };
  // The shared dialog: portaled to the page (it was fixed inside the sidebar's transformed aside,
  // trapped in its 268px), focus taken, kept and given back.
  return (
    <Dialog
      open={open}
      onExited={onExited}
      onClose={onClose}
      title={presets ? "Snooze" : "Custom snooze"}
      lead="Choose when snoozed threads return to your inbox."
      footer={
        <>
          <button type="button" onClick={onClose} className="h-8 rounded-md px-3 text-[12.5px] text-muted transition hover:bg-panel-2 hover:text-fg">
            Cancel
          </button>
          <button type="submit" form={formId} className="h-8 rounded-md bg-fg px-3 text-[12.5px] font-medium text-bg transition hover:opacity-85">
            Snooze
          </button>
        </>
      }
    >
      <form id={formId} onSubmit={submit}>
        {presets && (
          <div className="grid gap-px">
            {snoozePresets(Date.now()).map((p) => (
              <button key={p.label} type="button" onClick={() => done(p.until)} className="flex items-center justify-between rounded-md px-2 py-1.5 text-left text-[13px] text-muted transition hover:bg-panel-2 hover:text-fg">
                {p.label}
                <span className="text-[11.5px] text-subtle">{p.when}</span>
              </button>
            ))}
            <div className="my-2 h-px bg-line" />
          </div>
        )}
        <Segmented
          label="Snooze by"
          value={mode}
          onChange={(m) => {
            setMode(m);
            setError(null);
          }}
          options={[
            { value: "date", label: "Date and time" },
            { value: "duration", label: "Duration" },
          ]}
          className="mt-3 w-full [&>*]:flex-1"
        />
        {mode === "date" ? (
          <input
            type="datetime-local"
            aria-label="Wake at"
            value={date}
            onChange={(e) => {
              setDate(e.target.value);
              setError(null);
            }}
            className="mt-3 h-9 w-full rounded-md border border-line bg-bg px-2.5 font-mono text-[13px] text-fg outline-none focus:border-accent/60"
          />
        ) : (
          <div className="mt-3 flex gap-2">
            <input
              inputMode="decimal"
              aria-label="How long"
              value={amount}
              onChange={(e) => {
                setAmount(e.target.value);
                setError(null);
              }}
              className="h-9 w-20 rounded-md border border-line bg-bg px-2.5 font-mono text-[13px] text-fg outline-none focus:border-accent/60"
            />
            <Segmented label="Unit" value={unit} onChange={setUnit} options={UNITS.map((u) => ({ value: u.id, label: u.label }))} className="flex-1 [&>*]:flex-1" />
          </div>
        )}
        {error && <p className="mt-2 text-[12px] text-danger">{error}</p>}
      </form>
    </Dialog>
  );
}

/** No projects: what to do next, with the button for it (a project on a machine that's online, else a machine). */
function EmptySidebar({ data, readOnly, onAddMachine }: { data: AgentsData; readOnly?: boolean; onAddMachine?: () => void }) {
  const machines = [...data.machines.values()].map((r) => r.value);
  const online = machines.filter((m) => reachable(m));
  const [text, action] =
    online.length > 0
      ? ["Agents work in a project: a folder or a repository on one of your machines.", { label: "Add a project", run: () => openProjectDialog({ kind: "add", machine: online.length === 1 ? online[0].id : null }) }]
      : machines.length > 0
        ? ["Your machines are offline. Start roll agent up on one, or connect another.", onAddMachine && { label: "Add a machine", run: onAddMachine }]
        : ["Agents run on your computer or a rented sandbox. Connect one to add a project.", onAddMachine && { label: "Connect a machine", run: onAddMachine }];
  return (
    <div className="flex flex-col items-center gap-3 px-3 py-6 text-center">
      <p className="text-[12.5px] text-subtle">{text}</p>
      {action && !readOnly && (
        <button type="button" onClick={action.run} className="inline-flex h-7 items-center gap-1.5 rounded-md border border-line-2 px-2.5 text-[12.5px] text-soft transition-colors hover:border-line-3 hover:bg-fg/[0.04] hover:text-fg">
          <Plus className="size-3.5" />
          {action.label}
        </button>
      )}
    </div>
  );
}
