import { ArrowUpRight, CircleAlert, CornerDownRight, FolderGit2, FolderPlus, GitBranch, GitFork, GitPullRequest, LogIn, MoreHorizontal, Plus, RefreshCw, Settings2, SquareTerminal } from "lucide-react";
import { memo, useCallback, useEffect, useMemo, useState, type MouseEvent, type ReactNode } from "react";
import { saidFrom } from "@/lib/here";
import { useToolsArmed } from "./card-tools";
import { cloneLabel, coming, isBusy, isRunning, machineState, osName, reachable, type Machine, type Node, type Project, type ProviderInfo, type Request, type Run, type Terminal, type Thread } from "@/lib/agents-api";
import { newestRuns, projectStats, type ProjectStats } from "@/lib/agents-graph";
import { providersFor, waitingOnYou, type AgentsData } from "@/lib/agents-store";
import { setAgentsView } from "@/lib/agents-surface";
import { btn } from "../ui";
import { AutomationChip, useThreadOrigin } from "./automations/chip";
import { ChangeChip, changeStatusLabel, WorkChip } from "./change";
import { ContextMeter } from "./context-meter";
import { Menu } from "./menu";
import { openProjectDialog } from "@/lib/agents-project-dialogs";
import { PullLine } from "./project-settings";
import { PendingRequest } from "./pending-request";
import { SandboxPorts } from "./sandbox-ports";
import { SandboxPanel } from "./sandbox";
import { SandboxBot } from "./sandbox-bot";
import type { TeamRow } from "@/lib/bots-team";
import { ago, DeliveredText, modelName, providerName, shortPath, StatusDot, ThreadChanges, threadStatusLabel, usageLine } from "./shared";
import { orchestration, OrchestratorChip, StatusPill, threadDone, threadPill } from "./thread-status";
import { useCanvasFolds } from "./canvas-folds";
import { MachineIcon, ProjectIcon, tint as tintStyle } from "./identity";
import { LifetimeLine, RoleChip } from "./machine-role";
import { machineTint, projectColor, type Tint } from "@/lib/agents-identity";
import { useAgents } from "./use-agents";
import { useMachineActions } from "./machine-actions";
import { useProjectActions } from "./project-actions";
import { openMachineSettings, ProviderSetup } from "./provider-setup";
import { SignInPanel, startSignIn, useSignIns } from "./sign-in";
import { canRunAgents, notReadyReason, readiness } from "@/lib/agents-setup";
import { cn } from "./ui/cn";
import { fitWords, unbroken } from "./fit-words";
import { onThreadContextMenu, openThreadMenuAt, ThreadMenuButton } from "./thread-menu";
import { useLongPress } from "./thread-list";
import type { MenuItem as MenuEntry } from "./menu";
import { Tip } from "./ui/tooltip";
import { CardAccountNeeded, connectEntries, MachinePort, useCanvasAccess, ViaChips } from "./access";
import { useTiled } from "./fleet-context";
import { MachineUsage } from "./machine-usage";
import { CommandsRow } from "./commands";
import { Link } from "@/components/link";
import { rollProjectOf, useRollProjects } from "./roll-projects";
import { ProjectIcon as RollProjectIcon } from "../workspace/project-icon";

/**
 * The frame every canvas card shares: flat panel, hairline border, the whole card a drag handle.
 * `tint` is the colour of the project or machine it belongs to (docs/code/agents-design.md,
 * "Identity"): its children use it through `--tint`; `edge` paints the card's left edge in it, the
 * whole height and round with the corners. The tone keeps the rest of the border, so state always
 * reads over identity; a busy border breathes, one waiting on you holds still (globals.css), and
 * both, with a failed one's, stay a screen pixel at any zoom.
 */
export function Card({
  width,
  height,
  tone,
  tint,
  edge = false,
  children,
  className = "",
  onClick,
  onContextMenu,
  touch,
  label,
}: {
  width: number;
  /** A fixed height (a thread's card: every cell of a grid the same, rows aligned). */
  height?: number;
  tone?: "busy" | "waiting" | "error" | "muted" | "offline";
  tint?: Tint;
  edge?: boolean;
  children: ReactNode;
  className?: string;
  onClick?: (e: React.MouseEvent<HTMLDivElement>) => void;
  /** Its menu on a right-click (a thread's: thread-menu.tsx). */
  onContextMenu?: (e: React.MouseEvent) => void;
  /** A touch screen's long press (a thread's menu). */
  touch?: Pick<React.HTMLAttributes<HTMLDivElement>, "onPointerDown" | "onPointerMove" | "onPointerUp" | "onPointerCancel">;
  label?: string;
}) {
  // Offline is a state of its own, not a dimmed card: the frame turns dashed, everything in it reads.
  const border = tone === "busy" ? "border-accent/40" : tone === "waiting" ? "border-accent/45" : tone === "error" ? "border-danger/45" : tone === "offline" ? "border-dashed border-muted/50" : "border-line-2";
  return (
    <div
      data-drag
      data-tone={tone}
      // A card that opens is a group of its own controls plus the button that opens it (below): a
      // button wrapped round buttons reads as one, and the ones inside are never reached.
      role={!onClick && label ? "group" : undefined}
      aria-label={onClick ? undefined : label}
      onClick={onClick}
      onContextMenu={onContextMenu}
      {...touch}
      data-tint={tint}
      style={{ width, height, ...(tint ? tintStyle(tint) : null) }}
      className={`group/card relative rounded-xl border bg-panel text-[13px] shadow-card inset-shadow-highlight transition-[border-color,box-shadow,opacity] duration-150 ease-out ${border} ${tone === "muted" ? "opacity-60" : ""} ${
        onClick ? "cursor-pointer hover:shadow-card-hover" : "cursor-default"
      } ${onClick && !tone ? "hover:border-line-3" : ""} ${className}`}
    >
      {tint && edge && (
        <span aria-hidden data-edge className="pointer-events-none absolute -inset-px overflow-hidden rounded-[inherit]">
          <span className="absolute inset-y-0 left-0 w-[3px] bg-(--tint)" />
        </span>
      )}
      {onClick && (
        // The card's own button: the canvas's tab stop and arrows land on it, Enter or Space opens the
        // card (its click reaches the frame's), and a screen reader reads it as one control. It
        // covers the card for focus and its ring but lets the pointer through to what's inside.
        <button type="button" data-card-open aria-label={label ?? "Open"} className="pointer-events-none absolute inset-0 rounded-[inherit] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent/70" />
      )}
      {children}
    </div>
  );
}

/**
 * The header of a machine's or project's card: its colour at 6% behind it, flat (no gradient),
 * fading nothing; the body below stays the plain panel.
 */
function TintedHeader({ children }: { children: ReactNode }) {
  return <div data-head className="flex items-center gap-2.5 rounded-t-[11px] border-b border-line bg-(--tint)/[0.06] px-3 py-2.5">{children}</div>;
}

/**
 * A card's tools: a small floating toolbar over its top-right corner while the pointer is on it
 * (always on touch screens, and while one has keyboard focus). It takes no room in the card, so
 * names never truncate for buttons that aren't showing. Its buttons mount once they're first
 * needed (`useToolsArmed`). An invisible strip (`::before`) spans the gap down to the card: it's
 * part of the card, so the pointer on its way up to the toolbar never leaves the card's hover.
 */
export function HoverActions({ children, className = "", ...data }: { children: ReactNode; className?: string; "data-card-tools"?: boolean }) {
  const { armed, ref } = useToolsArmed();
  return (
    <div
      ref={ref}
      {...data}
      className={`pointer-events-none absolute right-2 bottom-[calc(100%+6px)] z-10 flex before:absolute before:inset-x-0 before:top-full before:h-2 before:content-[''] translate-y-1 items-center gap-0.5 rounded-lg border border-pop bg-popover p-0.5 text-fg/80 opacity-0 shadow-pop inset-shadow-highlight transition-[opacity,translate] duration-150 ease-out starting:translate-y-1! starting:opacity-0! motion-reduce:transition-none group-hover/card:pointer-events-auto group-hover/card:translate-y-0 group-hover/card:opacity-100 focus-within:pointer-events-auto focus-within:translate-y-0 focus-within:opacity-100 ${armed ? "" : "hidden"} ${className}`}
      data-nodrag
      data-touch-tools
    >
      {armed && children}
    </div>
  );
}

/** A card's button; `launch` also makes it a handle to drag onto the canvas (`p:…`, `m:…`, `t:…`). */
export function Tool({ label, onClick, disabled, launch, children }: { label: string; onClick: () => void; disabled?: boolean; launch?: string; children: ReactNode }) {
  return (
    <Tip label={label}>
    <button
      onClick={(e) => {
        e.stopPropagation();
        onClick();
      }}
      disabled={disabled}
      aria-label={label}
      data-launch={disabled ? undefined : launch}
      className={`grid size-6 place-items-center rounded-md transition-colors duration-150 hover:bg-panel-3 hover:text-fg disabled:opacity-30 [&>svg]:size-3.5 [&>svg]:stroke-[1.75] ${launch && !disabled ? "cursor-grab active:cursor-grabbing" : ""}`}
    >
      {children}
    </button>
    </Tip>
  );
}

function useRun() {
  const { client } = useAgents();
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const run = async (key: string, fn: () => Promise<unknown>) => {
    setBusy(key);
    setError(null);
    try {
      return await fn();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  };
  return { client, busy, error, run, setError };
}

// ── machine ──

/** `on`, once it has been for `ms` (from the start when it's on as this mounts). */
function useLasting(on: boolean, ms: number): boolean {
  const [since, setSince] = useState(on);
  useEffect(() => {
    if (!on) return setSince(false);
    const t = setTimeout(() => setSince(true), ms);
    return () => clearTimeout(t);
  }, [on, ms]);
  return since || (on && !ms);
}

export function MachineNode({ machine, bots = [], commands }: { machine: Machine; bots?: readonly TeamRow[]; commands?: { terminals: readonly Terminal[]; onPin?: (terminal: string) => void } }) {
  const { client, busy, error, run } = useRun();
  const { focus, startNew } = useAgents();
  // Adding a project is one dialog everywhere (project-new.tsx), never a form growing the card.
  const add = () => openProjectDialog({ kind: "add", machine: machine.id });
  const access = useCanvasAccess();
  const machineMenu = useMachineActions(machine);
  const connectTo = connectEntries(access, machine);
  const actions = connectTo ? [connectTo, ...machineMenu] : machineMenu;
  const info = machine.info;
  const sandbox = machine.sandbox;
  const botHome = bots.length > 0;
  const projects = [...client.data.projects.values()].filter((r) => r.machine === machine.id).length;
  const os = info ? `${osName(info.os)} · ${info.arch} · roll ${info.version}` : sandbox ? null : "Never connected";
  // A sandbox that isn't connected isn't "offline": it's asleep, stopped, or on its way up.
  const state = machineState(machine);
  // Shown too while the daemon is still probing them (it says hello without waiting).
  const listed = info?.providers.filter((p) => p.installed || p.checking) ?? [];
  // Two chips, the rest one "+4" (to the Providers settings: three names truncated on a card); a login to do or a probe going always shows.
  const chips = listed.length > 4 ? listed.filter((p, i) => i < 2 || p.auth === "missing" || p.checking) : listed;
  const more = listed.filter((p) => !chips.includes(p));
  // Among many machines its card is short: what's `data-spare` isn't shown (globals.css, `data-tiled`).
  const tiled = useTiled(`m:${machine.id}`);
  // Can't run an agent yet (no provider installed, or none logged in): the next step comes first.
  const ready = readiness(machine);
  const unready = machine.online && (ready.state === "none" || ready.state === "login");
  // A sandbox that just came up says so for the moment it takes to get its model access.
  const lasting = useLasting(unready, tiled ? 6000 : 0);
  const setup = unready && lasting;
  const login = (p: ProviderInfo) => run(`login:${p.id}`, () => startSignIn(client, machine, p));
  // A sign-in started from a chip (another provider on a machine that can already run agents).
  const signIns = useSignIns().filter((s) => s.machine === machine.id);
  const bare = true;
  const { enter, entered } = useCanvasFolds();
  const open = enter && entered !== machine.id ? () => enter(machine.id) : undefined;
  const openTerminal = () =>
    run("term", async () => {
      const r = await client.run<{ type: "created"; id: string }>(machine.id, { type: "terminal.open", cols: 100, rows: 26 }, "created");
      focus(`x:${r.id}`);
    });
  const identity = (
    <>
      <MachineIcon machine={machine} tile={!botHome} className={botHome ? "size-4" : "size-6"} />
      <span data-title title={machine.name} className={cn("min-w-0 flex-auto truncate", botHome ? "text-[12.5px] font-medium" : "text-[13.5px] font-semibold tracking-[-0.015em]")}>{machine.name}</span>
      {/* Its role gives way before its name does. */}
      {!tiled && <RoleChip machine={machine} className="shrink-[4]" />}
      <span className={`flex shrink-0 items-center gap-1.5 text-[11px] ${state === "offline" ? "text-muted" : "text-subtle"}`}>
        <StatusDot status={machine.online ? "online" : "offline"} />
        <span className={coming(state) ? "shimmer" : ""}>{state}</span>
      </span>
    </>
  );
  return (
    <div onClick={open && ((e) => onCardClick(e, open))} title={open ? `Only ${machine.name} and what's on it` : undefined} className={open ? "cursor-pointer" : undefined}>
    <Card width={272} tone={state === "offline" ? "offline" : undefined} tint={machineTint(machine)} label={`Machine ${machine.name}`}>
      <MachinePort machine={machine} />
      {botHome ? bots.map((row) => <SandboxBot key={row.bot.id} row={row} asleep={state === "asleep"} />) : <TintedHeader>{identity}</TintedHeader>}
      <HoverActions>
        {startNew && reachable(machine) && (
          <Tool label="New agent on this machine (or drag onto the canvas)" launch={`m:${machine.id}`} onClick={() => startNew(undefined, { machine: machine.id })}>
            <Plus />
          </Tool>
        )}
        {reachable(machine) && (
          <Tool label="Add a project" onClick={add}>
            <FolderPlus />
          </Tool>
        )}
        {machine.online && (
          <>
            <Tool label="Open a terminal" disabled={busy !== null} onClick={openTerminal}>
              <SquareTerminal />
            </Tool>
            <Tool label="Check providers again (after a login)" disabled={busy !== null} onClick={() => run("refresh", () => client.run(machine.id, { type: "provider.refresh" }))}>
              <RefreshCw className={busy === "refresh" ? "animate-spin motion-reduce:animate-none" : ""} />
            </Tool>
          </>
        )}
        <Tool label="Machine settings" onClick={() => setAgentsView({ kind: "settings", target: `m:${machine.id}` })}>
          <Settings2 />
        </Tool>
        <Menu label="More for this machine" className="[&>button]:size-6" trigger={<MoreHorizontal className="size-3.5" />} items={actions} />
      </HoverActions>
      <div data-body className={tiled ? "space-y-2 px-3 pt-2 pb-2.5" : "space-y-2.5 px-3 pt-2.5 pb-3"}>
        {botHome && <div className="flex items-center gap-2">{identity}</div>}
        {!botHome && os && (
          <p data-detail data-spare={bare} className="truncate font-mono text-[11px] text-subtle">
            {os}
          </p>
        )}
        {!machine.online && !sandbox && (
          <p className="text-[11.5px] text-muted">
            {machine.last_seen ? `Last seen ${ago(machine.last_seen)}.` : "Not connected yet."} <span className="whitespace-nowrap">Start it with <code className="font-mono text-fg">roll agent up</code>.</span>
          </p>
        )}
        {sandbox && <SandboxPanel machine={machine} botHome={botHome} tiled={tiled} />}
        <MachineUsage machine={machine} tiled={tiled} />
        <SandboxPorts machine={machine} />
        <LifetimeLine machine={machine} />
        {setup ? (
          // No provider, or none logged in: an agent can't run here yet; say what to do next.
          <ProviderSetup machine={machine} />
        ) : (
          listed.length > 0 && (!botHome || projects > 0 || listed.some((p) => p.auth === "missing" || p.checking)) && (
            // Wrapping, the "+3" went alone onto a line of its own: one line, names give way first.
            <ul data-spare={bare} className={cn("flex gap-1", more.length > 0 ? "flex-nowrap" : "flex-wrap")} aria-label="Providers">
              {chips.map((p) => (
                <li key={p.id} className="flex min-w-0">
                  {p.checking ? (
                    <span className="inline-flex items-center gap-1.5 rounded-md border border-line px-1.5 py-0.5 text-[11px] text-subtle" title={`Checking ${p.name}…`}>
                      <span className="size-1 rounded-full bg-subtle" aria-hidden />
                      <span className="shimmer">{p.name}</span>
                      <span className="sr-only">Checking…</span>
                    </span>
                  ) : p.auth === "missing" ? (
                    <button
                      data-nodrag
                      // A sandbox that's asleep or stopped takes it too: the command wakes it.
                      disabled={!reachable(machine) || busy !== null}
                      onClick={() => login(p)}
                      className="inline-flex items-center gap-1 rounded-md border border-dashed border-line-2 px-1.5 py-0.5 text-[11px] text-muted hover:border-subtle hover:text-fg disabled:opacity-40"
                      title={machine.online ? (p.detail ?? `Sign in to ${p.name}`) : `Sign in to ${p.name} (starts ${machine.name} first)`}
                    >
                      <LogIn className="size-3" /> {p.name}
                    </button>
                  ) : (
                    <span
                      className="inline-flex min-w-0 items-center gap-1.5 rounded-md border border-line px-1.5 py-0.5 text-[11px] text-muted"
                      title={[p.name, p.version, p.auth === "ready" ? "logged in" : p.detail].filter(Boolean).join(" · ") || undefined}
                    >
                      <span className={`size-1 shrink-0 rounded-full ${p.auth === "ready" && machine.online ? "bg-ok" : "bg-subtle"}`} role="img" aria-label={p.auth === "ready" ? "Logged in" : "Unknown"} />
                      <span className="truncate">{p.name}</span>
                    </span>
                  )}
                </li>
              ))}
              {more.length > 0 && (
                <li className="shrink-0">
                  <button
                    type="button"
                    data-nodrag
                    onClick={() => openMachineSettings(machine.id, "Providers")}
                    title={more.map((p) => p.name).join(", ")}
                    aria-label={`${more.length} more providers: ${more.map((p) => p.name).join(", ")}`}
                    className="inline-flex items-center rounded-md border border-line px-1.5 py-0.5 font-mono text-[11px] text-subtle transition-colors hover:border-line-2 hover:text-fg"
                  >
                    +{more.length}
                  </button>
                </li>
              )}
            </ul>
          )
        )}
        <ViaChips machine={machine} />
        {/* A sandbox always has the row (agents run commands on it all day): its card doesn't grow with the first. */}
        {commands && (commands.terminals.length > 0 || (sandbox && !botHome)) && <CommandsRow machine={machine} terminals={commands.terminals} onPin={commands.onPin} />}
        {!setup && <CardAccountNeeded machine={machine} />}
        {!setup && signIns.map((s) => <SignInPanel key={s.key} s={s} client={client} focus={focus} />)}
        {!botHome && reachable(machine) && projects === 0 && (
          <button data-nodrag data-spare={bare} onClick={add} className={`${btn} w-full justify-center`}>
            <FolderPlus className="size-3.5" /> Add a project
          </button>
        )}
        {error && (
          <p className="text-[12px] text-danger">
            {error}
          </p>
        )}
      </div>
    </Card>
    </div>
  );
}

/** A click on a card itself (not on what's in it) goes into it. */
function onCardClick(e: MouseEvent<HTMLElement>, enter: () => void) {
  if ((e.target as HTMLElement).closest("button, a, input, [role=menu], [role=menuitem], [data-nodrag]")) return;
  // The tap focused the card: on a touch screen its tools would stay over the next view.
  const slot = e.currentTarget.closest("[data-card]");
  if (slot?.contains(document.activeElement)) (document.activeElement as HTMLElement).blur();
  enter();
}

// ── project ──

export function ProjectNode({ project, machine }: { project: Project; machine: Machine | undefined }) {
  const { client, busy, error, run } = useRun();
  const { startNew, demo } = useAgents();
  // An asleep sandbox counts: what's sent to it wakes it.
  const online = reachable(machine);
  // Online is not enough: an agent needs a provider installed and logged in there.
  const runnable = canRunAgents(machine);
  const stats = projectStats(client.data, project.id);
  // The roll project its repo is in: named on the card, a link to its page.
  const home = rollProjectOf(useRollProjects(), project.repo);
  // The same actions everywhere a project shows (its settled and archived conversations among them).
  const actions = useProjectActions(project, { remove: () => void run("remove", () => client.run(machine!.id, { type: "project.remove", project: project.id })) });
  // A click goes into it, as F does. There, before its first thread: launch here, or open
  // settings if it can't run.
  const { drill, drilled, loose } = useCanvasFolds();
  const start = startNew && runnable && !project.clone_status ? () => startNew(project.id) : undefined;
  const open = !stats.threads ? start ?? (() => setAgentsView({ kind: "settings", target: `p:${project.id}` })) : undefined;
  const enter = drill && drilled !== project.id ? () => drill(project.id) : open;
  // Ready and with nothing in it: one row (what it is, where, and starting there), so the projects
  // with work keep the canvas.
  const bare = !!start && !stats.threads && !error;
  const tiled = useTiled(`p:${project.id}`);
  const title = enter !== open ? `Only ${project.name} and what's in it (F)` : start ? `Start an agent in ${project.name}` : `${project.name} settings`;
  const on = loose && machine && (
    <span className={cn("flex items-center gap-1 font-sans text-[11.5px] text-muted", bare ? "min-w-0" : "max-w-1/2 shrink-0")} title={`On ${machine.name}`}>
      <MachineIcon machine={machine} className="size-3.5 shrink-0" />
      <span className="truncate">{machine.name}</span>
    </span>
  );
  const tools = (
    <HoverActions>
      {startNew && !project.clone_status && (
        <Tool label={runnable ? "New agent here (or drag onto the canvas)" : (notReadyReason(machine) ?? "New agent here")} launch={`p:${project.id}`} disabled={!runnable} onClick={() => startNew(project.id)}>
          <Plus />
        </Tool>
      )}
      <Tool
        label="Open a terminal here"
        disabled={!online || busy !== null || !!project.clone_status}
        onClick={() => run("term", () => client.run(machine!.id, { type: "terminal.open", project: project.id, cols: 100, rows: 26 }))}
      >
        <SquareTerminal />
      </Tool>
      <Menu label="More for this project" className="[&>button]:size-6" trigger={<MoreHorizontal className="size-3.5" />} items={actions} />
    </HoverActions>
  );
  return (
    <div
      onClick={enter && ((e) => onCardClick(e, enter))}
      title={enter ? title : undefined}
      className={enter ? "cursor-pointer" : undefined}
    >
    {tiled ? (
      // In a tile: a label over its agents, no card of its own.
      <div data-drag role="group" aria-label={`Project ${project.name}`} style={{ width: 272, ...tintStyle(projectColor(project)) }} className="group/card relative rounded-lg px-1.5 transition-colors hover:bg-fg/[0.04]">
        <div className="flex h-7 items-center gap-2">
          <ProjectIcon project={project} className="size-4" />
          <span data-title className="min-w-0 truncate text-[12.5px] font-medium tracking-[-0.01em]">{project.name}</span>
          {project.clone_status ? (
            <span className={`ml-auto min-w-0 truncate text-[11px] ${project.clone_status.status === "failed" ? "text-danger" : "text-accent"}`}>{cloneLabel(project.clone_status)}</span>
          ) : (
            project.git?.branch && (
              <span className="ml-auto flex min-w-0 items-center gap-1 font-mono text-[10.5px] text-subtle" title={project.git.dirty ? `${project.git.branch}, with uncommitted changes` : project.git.branch}>
                <GitBranch className="size-3 shrink-0" />
                <span className="truncate">{project.git.branch}</span>
                {project.git.dirty && <span className="size-1 shrink-0 rounded-full bg-muted" role="img" aria-label="dirty" />}
              </span>
            )
          )}
          {bare && (
            <button data-nodrag onClick={start} aria-label={`Start an agent in ${project.name}`} className="flex h-5 shrink-0 items-center gap-1 rounded-md px-1.5 text-[11px] text-muted transition-colors hover:bg-fg/[0.08] hover:text-fg">
              <Plus className="size-3" /> Start
            </button>
          )}
          {tools}
        </div>
        {error && <p className="pb-1.5 text-[11.5px] text-danger">{error}</p>}
      </div>
    ) : (
    <Card width={272} tint={projectColor(project)} label={`Project ${project.name}`}>
      <TintedHeader>
        <ProjectIcon project={project} className="size-6" />
        <span data-title className={`min-w-0 truncate text-[13.5px] font-semibold tracking-[-0.015em] ${bare ? "" : "flex-1"}`}>{project.name}</span>
        {bare && on && <span className="flex min-w-0 flex-1 shrink-[99] justify-end">{on}</span>}
        {bare && !on && (
          <span className="min-w-0 flex-1 shrink-[99] truncate font-mono text-[11px] text-subtle" title={project.path}>
            <span>{project.repo ? `${project.repo.owner}/${project.repo.repo}` : shortPath(project.path, machine?.info?.home)}</span>
          </span>
        )}
        {bare && (
          <button data-nodrag onClick={start} aria-label={`Start an agent in ${project.name}`} className={`${btn} shrink-0`}>
            <Plus className="size-3.5" /> Start
          </button>
        )}
        {!stats.threads && !bare && <span className="text-[11.5px] text-subtle">0 threads</span>}
        {tools}
      </TintedHeader>
      {!bare && <div className="flex items-center gap-2 px-3 pt-2.5 pb-3 font-mono text-[11px] text-subtle">
        {project.git?.branch && (
          <span className="flex shrink-0 items-center gap-1" title={project.git.dirty ? "Uncommitted changes" : undefined}>
            <GitBranch className="size-3" />
            {project.git.branch}
            {project.git.dirty && <span className="size-1 rounded-full bg-muted" role="img" aria-label="dirty" />}
          </span>
        )}
        <span className="min-w-0 flex-1 truncate" title={project.path}>
          <span>{project.repo ? `${project.repo.owner}/${project.repo.repo}` : shortPath(project.path, machine?.info?.home)}</span>
        </span>
        {project.repo && !demo && (
          <a data-nodrag href={`/${project.repo.owner}/${project.repo.repo}`} className="shrink-0 hover:text-fg" aria-label="Open the repo" title="Open the repo">
            <ArrowUpRight className="size-3" />
          </a>
        )}
        {home && (
          <Link data-nodrag href={`/dashboard/projects/${home.id}`} title={`In ${home.name}: open its page`} className="flex max-w-1/2 shrink-0 items-center gap-1.5 font-sans text-[11.5px] text-muted transition-colors hover:text-fg">
            <RollProjectIcon project={home} className="size-3.5" />
            <span className="truncate">{home.name}</span>
          </Link>
        )}
        {on}
      </div>}
      {stats.threads > 0 && <StatsRows stats={stats} providers={providersFor(client.data, machine?.id)} />}
      {!bare && project.settings.auto_pull && project.pull && <PullLine pull={project.pull} className="mx-3 mb-3 -mt-1" />}
      {project.clone_status && (
        <p role="status" className={`px-3 pb-3 text-[12px] ${project.clone_status.status === "failed" ? "text-danger" : "text-accent"}`}>
          {cloneLabel(project.clone_status)}
        </p>
      )}
      {!project.clone_status && !stats.threads && startNew && online && !start && (
        // The machine can't run one yet: its card has the steps; this says where.
        <p className="px-3 pb-3 text-[11.5px] text-subtle">
          {notReadyReason(machine)}.{" "}
          <button type="button" data-nodrag onClick={() => openMachineSettings(machine!.id, "Providers")} className="text-muted underline-offset-2 hover:text-fg hover:underline">
            Set one up
          </button>
        </p>
      )}
      {error && (
        <p className="px-3 pb-3 text-[12px] text-danger">
          <span>{error}</span>
        </p>
      )}
    </Card>
    )}
    </div>
  );
}

/** Its work, the PRs it made and the agents in it. */
function StatsRows({ stats, providers }: { stats: ProjectStats; providers: readonly ProviderInfo[] }) {
  const landed = stats.changes.filter((c) => c.status === "landed").length;
  const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;
  return (
    <div data-detail className="mx-3 mb-3 space-y-1 border-t border-line pt-2.5 text-[11px] text-subtle">
      <StatusStrip stats={stats} />
      <p className="flex items-center gap-1.5">
        <span className="min-w-0 truncate">
          {plural(stats.threads, "thread", "threads")}
          {stats.waiting > 0 && <span className="text-accent"> · {stats.waiting} need you</span>}
          {stats.running > 0 && <span className="text-fg"> · {stats.running} running</span>}
          {stats.failed > 0 && <span className="text-danger"> · {stats.failed} failed</span>}
          {stats.done > 0 && <span className="text-ok"> · {stats.done} done</span>}
        </span>
        {stats.changes.length > 0 && (
          <span className="ml-auto flex shrink-0 items-center gap-1" title={stats.changes.map((c) => `#${c.number} ${changeStatusLabel[c.status]}`).join(" · ")}>
            <GitPullRequest className="size-3" />
            {plural(stats.changes.length, "PR", "PRs")}
            {landed > 0 && <span className="text-ok">· {landed} landed</span>}
          </span>
        )}
      </p>
      <p className="truncate text-muted" aria-label="Agents in this project" title={stats.agents.map((a) => `${providerName(providers, a.provider)}: ${plural(a.threads, "thread", "threads")}`).join(", ")}>
        {fitWords([...stats.agents.map((a) => `${providerName(providers, a.provider)}${a.threads > 1 ? ` ×${a.threads}` : ""}`), ...(stats.cost_usd != null ? [`$${stats.cost_usd.toFixed(2)}`] : [])].join(" · "), 246, 11, /( · )/)}
      </p>
    </div>
  );
}

/**
 * Where a project's threads stand at a glance: one hairline bar split in proportion, needs you and
 * running in the accent, failed in red, done in green, the quiet rest in the line colour.
 */
function StatusStrip({ stats }: { stats: ProjectStats }) {
  // Only quiet threads: nothing to say, and an empty track reads as a lip under the card.
  if (stats.threads < 2 || stats.waiting + stats.running + stats.failed + stats.done === 0) return null;
  const quiet = Math.max(0, stats.threads - stats.waiting - stats.running - stats.failed - stats.done);
  const parts: [number, string][] = [
    [stats.waiting, "bg-accent"],
    [stats.running, "bg-accent/50"],
    [stats.failed, "bg-danger"],
    [stats.done, "bg-ok/70"],
    [quiet, "bg-fg/12"],
  ];
  return (
    <div aria-hidden className="mb-1.5 flex h-1 gap-px overflow-hidden rounded-full">
      {parts.map(([n, tone], i) => n > 0 && <span key={i} className={tone} style={{ flexGrow: n, flexBasis: 0, minWidth: 3 }} />)}
    </div>
  );
}

// ── thread ──

/**
 * A thread as T3 Code's thread rows show it, as a card: the project (its monogram and name) and the
 * machine it runs on, the status pill, the title and what it's doing, the PR and work item it's
 * attached to, its worktree and running terminals, and what it cost. A finished run you haven't
 * opened yet gives it T3's completed tone: a green border.
 */
export function ThreadNode({ thread, machine }: { thread: Thread; machine: Machine | undefined }) {
  const facts = useThreadFacts(useAgents().client.data);
  return <ThreadCard thread={thread} machine={machine} {...facts(thread)} />;
}

const NO_REQUESTS: readonly Request[] = [];
const NO_PROVIDERS: readonly ProviderInfo[] = [];

/** What a thread's card shows besides the thread and its machine (`useThreadFacts`). */
export interface ThreadFacts {
  project: Project | undefined;
  /** Its running run, else its newest. */
  lastRun: Run | undefined;
  /** Its requests waiting for an answer. */
  pending: readonly Request[];
  /** Its terminals still running. */
  terminals: number;
  /** An orchestrator's agents (`orchestration`). */
  orchestrated: ReturnType<typeof orchestration> | null;
}

/**
 * Each thread card's facts, indexed once per change of what they read: a card used to scan every
 * run, request, terminal and thread itself (200 cards: 200 scans each render). Unchanged facts keep
 * their identity, so a memoised `ThreadCard` renders again only when its own thread's changed.
 */
export function useThreadFacts(data: AgentsData): (thread: Thread) => ThreadFacts {
  const newest = useMemo(() => newestRuns(data), [data.runs]); // eslint-disable-line react-hooks/exhaustive-deps
  const pending = useMemo(() => {
    const out = new Map<string, Request[]>();
    for (const r of data.requests.values()) if (r.value.status === "pending") out.set(r.value.thread, [...(out.get(r.value.thread) ?? []), r.value]);
    return out;
  }, [data.requests]);
  const terminals = useMemo(() => {
    const out = new Map<string, number>();
    for (const r of data.terminals.values()) if (r.value.thread && r.value.status !== "exited") out.set(r.value.thread, (out.get(r.value.thread) ?? 0) + 1);
    return out;
  }, [data.terminals]);
  const orchestrated = useMemo(() => {
    const all = [...data.threads.values()].map((r) => r.value);
    return new Map(all.filter((t) => t.orchestrator).map((t) => [t.id, orchestration(t, all)]));
  }, [data.threads]);
  const { runs, projects } = data;
  return useCallback(
    (t: Thread) => ({
      project: projects.get(t.project)?.value,
      lastRun: t.active_run ? runs.get(t.active_run)?.value : newest.get(t.id),
      pending: pending.get(t.id) ?? NO_REQUESTS,
      terminals: terminals.get(t.id) ?? 0,
      orchestrated: orchestrated.get(t.id) ?? null,
    }),
    [projects, runs, newest, pending, terminals, orchestrated],
  );
}

/** A thread's card from its facts alone, so it renders again only when they change. */
/** A thread card's height on the canvas: fixed, so a grid's rows line up and its cells match. */
export const THREAD_H = 128;
/** …and in a machine's tile, where it's two lines. */
export const TILE_THREAD_H = 54;
/** The width a thread card's lines have (its 296 less its padding). */
const LINE_W = 268;

/** A fork or subagent shown inside the thread it came from (`absorbChildren`): a row on its card. */
export interface InsideRow {
  key: string;
  /** The thread to open (a provider's subagent opens its thread). */
  thread: string;
  kind: "fork" | "subagent";
  title: string;
  status: "running" | "waiting" | "error" | "done" | "idle";
}

/** A thread's card from its facts alone, so it renders again only when they change. */
export const ThreadCard = memo(function ThreadCard({
  thread,
  machine,
  project,
  lastRun,
  pending,
  terminals,
  orchestrated,
  inside,
  section,
  tools,
  menu,
}: {
  thread: Thread;
  machine: Machine | undefined;
  inside?: readonly InsideRow[];
  section?: string | null;
  /** The place's own tools, first in the card's (the canvas's pins). */
  tools?: ReactNode;
  /** The place's own items in the thread's menu (pin and unpin on the canvas). */
  menu?: () => MenuEntry[];
} & ThreadFacts) {
  const { client, openThread, startNew, readOnly } = useAgents();
  const tiled = useTiled(`t:${thread.id}`);
  const providers = machine?.info?.providers ?? NO_PROVIDERS;
  const { run: runFork, error: forkError } = useRun();
  // A touch screen has no right-click: a long press opens the menu where the finger is.
  const { consumed: _pressed, onContextMenu: _ctx, ...press } = useLongPress((at) => openThreadMenuAt(thread.id, at, menu));
  // A fork from the card (T3's fork from the latest point): click, or drag the handle onto the canvas.
  const forkable = !!startNew && !readOnly && thread.archived_at === null && reachable(machine) && providers.find((p) => p.id === thread.provider)?.capabilities.fork !== false;
  const fork = () =>
    runFork("fork", async () => {
      const r = await client.run<{ type: "created"; id: string }>(machine!.id, { type: "thread.fork", thread: thread.id }, "created");
      openThread(r.id);
    });
  const running = isRunning(thread.status);
  // A fork or subagent of it failed: so did this card's work, whatever its own run says.
  const childFailed = inside?.find((r) => r.status === "error");
  // The card doesn't load runs: the thread record says whether its newest run left a plan (T3's sidebar "Plan ready").
  // Its machine went away mid-work: nothing moves until it's back, so it isn't framed as working.
  const offline = isBusy(thread.status) && thread.archived_at === null && !!machine && !reachable(machine);
  let pill = threadPill(thread, pending, lastRun, thread.plan_ready && thread.interaction_mode === "plan", offline);
  if (childFailed && (!pill || pill.tone === "ok")) pill = { label: `${childFailed.kind === "fork" ? "Fork" : "Subagent"} failed`, tone: "danger", pulse: false };
  // In a Done section the header says it: the cards show when instead of a green each.
  if (section === "done" && pill?.tone === "ok") pill = null;
  const usage = usageLine(thread.usage);
  const model = modelName(providers, thread.provider, thread.model);
  // Started by an automation: its tag, opening the run.
  const origin = useThreadOrigin(thread.id);
  // Its frame says what needs you, works or failed (and keeps saying it at any zoom); done is the
  // pill's alone (a green frame and a green "Completed" said it twice).
  const tone = thread.status === "error" || childFailed ? "error" : offline ? "muted" : pending.length ? "waiting" : isBusy(thread.status) ? "busy" : thread.archived_at ? "muted" : undefined;
  // A fork on its own card (what it came from isn't on the canvas): it says so first.
  const forkOf = thread.lineage?.relation === "fork" ? (client.data.threads.get(thread.lineage.parent)?.value.title ?? "a settled thread") : null;
  // Waiting on you: what it asks (the pill says that it waits). Failed: why, unless that only says
  // "failed" again (the pill does), then what it was asked.
  const asks = pending[0] ? requestAsks(pending[0]) : null;
  const error = thread.error && !GENERIC_FAILURE.test(thread.error.trim()) ? thread.error : null;
  const delivered = !!lastRun?.delivers?.length && thread.status !== "waiting" && !thread.error;
  const line = error ? null : asks ? asks : running ? (thread.activity ?? threadStatusLabel[thread.status]) : thread.status === "waiting" ? (thread.activity ?? null) : delivered ? null : lastRun ? saidFrom(lastRun.prompt).text : null;
  // Idle with nothing to say but the last prompt: no line when that's the title again.
  const said = !!(error || delivered || (line && !(!asks && !running && line.trim().toLowerCase() === thread.title.trim().toLowerCase())) || (!lastRun && thread.status === "idle" && !thread.error));
  const lineW = tiled ? 246 : LINE_W;
  const says = said && (
        <p className={`${tiled ? "mt-0.5 text-[11.5px]" : "mt-1 text-[12px]"} truncate ${error ? "text-danger" : running || pending.length ? "" : "text-muted"}`}>
          {error ? (
            <span className="flex items-center gap-1">
              <CircleAlert className="size-3 shrink-0" /> <span className="truncate">{fitWords(error, lineW - 16)}</span>
            </span>
          ) : asks ? (
            fitWords(asks, lineW)
          ) : running ? (
            <span className="shimmer">{fitWords(line ?? "", lineW)}</span>
          ) : delivered && lastRun ? (
            <DeliveredText run={lastRun} />
          ) : line ? (
            fitWords(line, lineW)
          ) : (
            <span className="text-subtle">No runs yet</span>
          )}
        </p>
  );
  const actions = !readOnly && (
    <HoverActions data-card-tools>
      {tools}
      {forkable && (
        <Tool label="Fork (or drag onto the canvas)" launch={`t:${thread.id}`} onClick={fork}>
          <GitFork />
        </Tool>
      )}
      <ThreadMenuButton thread={thread.id} extra={menu} />
    </HoverActions>
  );
  const many = pending.length > 1 && (
    <span className="mt-px shrink-0 rounded-full bg-accent px-1.5 py-px font-mono text-[10.5px] font-semibold text-white tabular-nums" title={`${pending.length} waiting for you`}>
      {pending.length}
    </span>
  );
  const when = pill ? (
    <StatusPill pill={pill} />
  ) : (
    <span className="text-[11px] text-subtle tabular-nums" title="Last activity">
      {ago(lastActive(thread, lastRun))}
    </span>
  );
  const frame = {
    tone,
    tint: project ? projectColor(project) : undefined,
    edge: true,
    onClick: () => openThread(thread.id),
    onContextMenu: readOnly ? undefined : (e: React.MouseEvent) => onThreadContextMenu(e, thread.id, menu),
    touch: readOnly ? undefined : press,
    label: `Thread ${thread.title}`,
  } as const;
  const failed = forkError && (
    <p role="alert" className="absolute inset-x-3.5 -bottom-6 truncate text-[11.5px] text-danger">
      Couldn&apos;t fork: {forkError}
    </p>
  );
  // In a machine's tile: what it's called, how it stands and what it's doing, in two lines.
  if (tiled)
    return (
      <Card width={272} height={TILE_THREAD_H} {...frame}>
        <div className="flex h-full flex-col justify-center pr-3 pl-3.5">
          <div className="flex items-center gap-2">
            <p data-title title={thread.title} className="min-w-0 flex-1 truncate text-[12.5px] leading-snug font-medium tracking-[-0.01em]">{thread.title}</p>
            {many}
            {when}
            {actions}
          </div>
          {says || (
            <p className="mt-0.5 truncate text-[11.5px] text-subtle">
              {providerName(providers, thread.provider)}
              {model && ` · ${model}`}
            </p>
          )}
          {failed}
        </div>
      </Card>
    );
  // Where it sits says its project and machine (the tree, its colour): the card says what tells it apart.
  return (
    <Card
      width={296}
      height={THREAD_H}
      {...frame}
    >
      <div className="flex h-full flex-col px-3.5 pt-2.5 pb-2.5">
        <div className="flex h-4 min-w-0 items-center gap-1.5 text-[11px] text-subtle">
          {forkOf ? (
            <span className="flex min-w-0 items-center gap-1 text-muted" title={`Fork of ${forkOf}`}>
              <GitFork className="size-3 shrink-0" aria-hidden />
              <span className="truncate">Fork of {forkOf}</span>
            </span>
          ) : (
            <span className="min-w-0 truncate" title={machine ? `On ${machine.name}` : undefined}>
              {providerName(providers, thread.provider)}
              {model && ` · ${model}`}
              {thread.interaction_mode === "plan" && " · plan"}
              {thread.queued.length > 0 && ` · ${thread.queued.length} queued`}
            </span>
          )}
          <span className="ml-auto flex shrink-0 items-center gap-1.5">
            {when}
          </span>
        </div>
        <div className="mt-1.5 flex items-start gap-2">
          {/* With nothing more to say, the title has the room (no empty body under one line). */}
          <p data-title className={`${said ? "line-clamp-2" : "line-clamp-3"} min-w-0 flex-1 text-[13.5px] leading-snug font-medium tracking-[-0.01em]`}>
            <span>{unbroken(thread.title).map((w, i) => (typeof w === "string" ? w : <span key={i} className="whitespace-nowrap">{w.nowrap}</span>))}</span>
          </p>
          {/* One toolbar: the place's own (pins), Fork, then everything else in ⋯ (T3's thread menu). */}
          {actions}
          {/* Several asks: how many (one is the pill and the line already). */}
          {many}
        </div>
        {says}
        {/* Whole chips or none: a chip that doesn't fit wraps onto a hidden second line rather than
            losing its meaning. The empty first item keeps the first line from being empty, so even
            one chip wider than the row goes there (a line's first item stays however wide it is). */}
        <div data-detail className="mt-auto flex min-w-0 items-end gap-2 pt-1.5 text-[11px] text-subtle">
          <div className="flex h-[19px] min-w-0 flex-1 flex-wrap items-center gap-x-1.5 gap-y-2 overflow-hidden before:-mr-1.5 before:h-[19px] before:content-[''] [&>*]:max-w-none [&>*]:shrink-0">
            {inside?.length ? <InsideChip rows={inside} onOpen={openThread} /> : null}
            {orchestrated && <OrchestratorChip {...orchestrated} onOpen={openThread} />}
            {thread.change && <ChangeChip change={thread.change} />}
            {thread.work && <WorkChip work={thread.work} className="min-w-0" />}
            {origin && <AutomationChip origin={origin} />}
            {thread.worktree && !thread.work && (
              <span className="flex min-w-0 items-center gap-1 font-mono" role="img" aria-label={`Worktree ${thread.worktree.branch}`} title={`Worktree: ${thread.worktree.path} (${thread.worktree.branch})`}>
                <FolderGit2 className="size-3 shrink-0" />
                <span className="truncate">{thread.worktree.branch}</span>
              </span>
            )}
            {terminals > 0 && (
              <span className="flex shrink-0 items-center gap-0.5" role="img" aria-label={`${terminals} terminal${terminals === 1 ? "" : "s"} running`} title="Terminal process running">
                <SquareTerminal className="size-3" />
                {terminals > 1 && <span className="font-mono tabular-nums">{terminals}</span>}
              </span>
            )}
          </div>
          <span className="flex h-[19px] shrink-0 items-center gap-1.5 font-mono text-[10.5px]">
            {usage}
            <ThreadChanges thread={thread} last={lastRun} />
            {thread.context && <ContextMeter context={thread.context} size={12} label />}
          </span>
        </div>
        {failed}
      </div>
    </Card>
  );
});

/** Each host card's inside rows (`absorbChildren`'s `inside`), from the records. */
export function insideRows(data: AgentsData, inside: ReadonlyMap<string, readonly string[]>): Map<string, InsideRow[]> {
  const out = new Map<string, InsideRow[]>();
  if (!inside.size) return out;
  const newest = newestRuns(data);
  const waiting = waitingOnYou(data);
  for (const [host, keys] of inside) {
    const rows: InsideRow[] = [];
    for (const k of keys) {
      if (k.startsWith("t:")) {
        const t = data.threads.get(k.slice(2))?.value;
        if (!t) continue;
        const status = waiting.has(t.id) ? "waiting" : isBusy(t.status) ? "running" : t.status === "error" ? "error" : threadDone(t, newest.get(t.id)) ? "done" : "idle";
        rows.push({ key: k, thread: t.id, kind: t.lineage?.relation === "fork" ? "fork" : "subagent", title: t.title, status });
      } else if (k.startsWith("s:")) {
        const n = [...data.nodes.values()].map((m) => m.get(k.slice(2))).find(Boolean)?.value;
        if (!n || n.body.type !== "subagent") continue;
        rows.push({ key: k, thread: n.thread, kind: "subagent", title: n.body.agent, status: n.status === "running" ? "running" : n.status === "failed" ? "error" : "done" });
      }
    }
    if (rows.length) out.set(host, rows);
  }
  return out;
}

/**
 * The forks and subagents shown inside a thread's card: the one that matters most (failing,
 * working, waiting), with how many more; a click opens it.
 */
function InsideChip({ rows, onOpen }: { rows: readonly InsideRow[]; onOpen: (thread: string) => void }) {
  const rank = { error: 0, waiting: 1, running: 2, idle: 3, done: 4 } as const;
  const first = [...rows].sort((a, b) => rank[a.status] - rank[b.status])[0];
  const forks = rows.filter((r) => r.kind === "fork").length;
  const label = `${forks ? `${forks} fork${forks === 1 ? "" : "s"}` : ""}${forks && forks < rows.length ? ", " : ""}${rows.length - forks ? `${rows.length - forks} subagent${rows.length - forks === 1 ? "" : "s"}` : ""}`;
  const dot = first.status === "error" ? "error" : first.status === "running" ? "running" : first.status === "waiting" ? "waiting" : "idle";
  // A chip is whole or dropped (never "Try a compact ta…"): a long title gives way to its kind.
  const name = first.title.length <= 22 ? first.title : first.kind === "fork" ? "Fork" : "Subagent";
  return (
    <button
      type="button"
      data-nodrag
      onClick={(e) => {
        e.stopPropagation();
        onOpen(first.thread);
      }}
      title={`${label}: ${rows.map((r) => r.title).join(", ")}`}
      aria-label={`${label}. Open ${first.title}`}
      className="flex min-w-0 shrink items-center gap-1 rounded-md border border-line px-1.5 py-0.5 text-muted transition-colors duration-150 hover:border-line-2 hover:text-fg"
    >
      {first.kind === "fork" ? <GitFork className="size-3 shrink-0" aria-hidden /> : <CornerDownRight className="size-3 shrink-0" aria-hidden />}
      <StatusDot status={dot} />
      <span className={first.status === "error" ? "text-danger" : ""}>{name}</span>
      {rows.length > 1 && <span className="shrink-0 font-mono tabular-nums">+{rows.length - 1}</span>}
    </button>
  );
}

/**
 * When the thread last did something: made, its newest run asked for or ended. Not `updated_at`,
 * which a settle, an undo or a rename moves too (a settle undone said "just now").
 */
function lastActive(thread: Thread, run: Run | undefined): number {
  return run ? Math.max(thread.created_at, run.requested_at, run.completed_at ?? 0) : thread.created_at;
}

/** An error that says no more than the "Failed" pill. */
const GENERIC_FAILURE = /^(the )?(run )?failed\.?$/i;

/** What a request asks, in a line: an approval's title, else its first question. */
function requestAsks(r: Request): string {
  return r.body.type === "approval" ? r.body.title : (r.body.questions[0]?.question ?? "Waiting for your answer");
}



// ── provider subagent ──

export function SubagentNode({ node }: { node: Node }) {
  const { openThread, client } = useAgents();
  if (node.body.type !== "subagent") return null;
  const b = node.body;
  const running = node.status === "running";
  const project = client.data.projects.get(client.data.threads.get(node.thread)?.value.project ?? "")?.value;
  return (
    <Card width={240} tone={running ? "busy" : undefined} tint={project ? projectColor(project) : undefined} edge onClick={() => openThread(node.thread)} label={`Subagent ${b.agent}`}>
      <div className="px-3 py-2.5">
        <p className="flex items-center gap-1.5 text-[12px] font-medium">
          <StatusDot status={running ? "running" : node.status === "failed" ? "error" : "idle"} />
          {b.agent}
          <span className="ml-auto text-[10.5px] font-normal text-subtle">{running ? <span className="shimmer">working</span> : node.status}</span>
        </p>
        <p className="mt-1 line-clamp-2 pl-3 text-[11.5px] text-muted">{b.result ?? b.prompt}</p>
      </div>
    </Card>
  );
}

// ── request beside its thread ──

/**
 * A request beside its thread, answered right on the card: approvals and plans with their buttons,
 * questions one at a time with their options (T3's user-input panel), and the last step that led
 * to it above (`PendingRequest`). No need to open the conversation. Framed as its thread is (the
 * project's edge, the waiting tone), so it reads as that thread's, and bounded: a long plan folds.
 */
export function RequestNode({ request }: { request: Request }) {
  const { client, openThread, readOnly } = useAgents();
  const rec = client.data.threads.get(request.thread);
  const machine = rec?.machine;
  const project = rec ? client.data.projects.get(rec.value.project)?.value : undefined;
  return (
    <Card width={296} tone="waiting" tint={project ? projectColor(project) : undefined} edge label="Waiting for you">
      <div className="px-3.5 py-3" data-nodrag>
        <PendingRequest
          request={request}
          data={client.data}
          compact
          onOpen={() => openThread(request.thread)}
          onRespond={readOnly ? undefined : (response) => client.run(machine!, { type: "request.respond", request: request.id, response })}
        />
      </div>
    </Card>
  );
}
