/**
 * What can be done with a project, the same everywhere it shows (docs/code/agents.md,
 * "Projects"): its card's ⋯, its group in the sidebar
 * and ⌘K's "Project: …". `useProjectActions` is the one list; `ProjectDialogs` shows the dialogs
 * they open (one host for the page).
 *
 * "Run on another machine or a sandbox" (`PlaceRepo`, also a workspace project's Agents when no
 * machine has its repo yet) clones a roll code repo (`project.add` with `clone`) onto one of the
 * owner's machines, waking a sandbox that's asleep, or onto a sandbox rented for it (it waits for
 * the sandbox's daemon to say hello first), and offers to start an agent there, each step shown
 * as it happens. T3 has the clone half as "Add to another machine"
 * (`AddProjectToMachineDialog.tsx`); roll can bring the machine too. A rented sandbox is made for
 * the workspace project that holds the repo, so it bills that project's namespace and moves with
 * the project.
 */

import { ArrowDownToLine, ArrowUpRight, Archive, Check, ChevronLeft, ChevronRight, Cloud, Focus, KeyRound, Pin, PinOff, Plus, Settings2, Trash2 } from "lucide-react";
import { useEffect, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { cloneLabel, commandId, expectOk, machineState, osName, reachable, type Machine, type Project, type PullOutcome, type RepoRef, type Reply } from "@/lib/agents-api";
import type { AgentsData } from "@/lib/agents-store";
import { shelfOf } from "@/lib/agents-inbox";
import { closeProjectDialog, openProjectDialog, useProjectDialog } from "@/lib/agents-project-dialogs";
import { openShelf } from "@/lib/agents-shelf";
import { canRunAgents, readiness } from "@/lib/agents-setup";
import { setAgentsView } from "@/lib/agents-surface";
import { formatHourly, sandboxProjectFor } from "@/lib/sandboxes-api";
import { workspaceState } from "@/lib/workspace-store";
import { btn, input, primary } from "../ui";
import { SandboxCheckout, SandboxSizePicker } from "./sandbox-size";
import { SandboxesProblem } from "./sandbox";
import { MachineIcon } from "./identity";
import { groupByRole, roleMachine } from "@/lib/machine-roles";
import { CopySandboxDialog } from "./copy-sandbox";
import { DiskDialog } from "./disk-size";
import { FreeSpaceDialog } from "./free-space";
import { RenameMachineDialog } from "./machine-actions";
import { useCanvasProjects, type CanvasProjects } from "./machine-projects";
import { AddProjectDialog, reopenAfterGithub } from "./project-new";
import type { MenuItem } from "./menu";
import { showInboxToast } from "./threads-sidebar";
import { SlidePages } from "./slide-pages";
import { Dialog, useKept } from "./ui/dialog";
import { openMachineSettings } from "./provider-setup";
import { useAddedProject, useAgents, type AgentsCtx } from "./use-agents";

/** How many of a project's conversations are settled, snoozed or archived. */
export function shelvedIn(data: AgentsData, project: string, now = Date.now()): number {
  let n = 0;
  for (const r of data.threads.values()) if (r.value.project === project && r.value.lineage?.relation !== "subagent" && shelfOf(r.value, now) !== "active") n++;
  return n;
}

/** What building a project's actions needs from the surface. */
export type ProjectActionsEnv = Pick<AgentsCtx, "client" | "startNew" | "focusProject" | "demo" | "services" | "readOnly"> & { canvas: CanvasProjects };

/** What a pull did, in a sentence. */
export function pullSentence(name: string, outcome: PullOutcome): string {
  switch (outcome.status) {
    case "pulled":
      return `Pulled ${outcome.commits} commit${outcome.commits === 1 ? "" : "s"} into ${name}`;
    case "up_to_date":
      return `${name} is up to date`;
    case "skipped":
      return `Didn't pull ${name}: ${outcome.message}`;
    case "failed":
      return `Couldn't pull ${name}: ${outcome.message}`;
  }
}

/**
 * A project's actions, in this order: new agent here, on another machine or a sandbox, focus on it only, pin
 * it onto the view (on the canvas), pull, open it in roll code, settings, its settled and archived
 * conversations; `remove` adds "Remove from roll" last.
 */
export function projectActions(env: ProjectActionsEnv, project: Project, opts: { remove?: () => void } = {}): MenuItem[] {
  const { client, startNew, focusProject, demo, services, readOnly, canvas } = env;
  const machineId = client.data.projects.get(project.id)?.machine;
  const machine = machineId ? client.data.machines.get(machineId)?.value : undefined;
  const online = reachable(machine);
  const setup = readiness(machine);
  const kept = canvas.kept(project.id);
  const shelved = shelvedIn(client.data, project.id);
  const pull = async () => {
    if (!machine) return;
    try {
      const r = await client.run<Extract<Reply, { type: "pulled" }>>(machine.id, { type: "project.pull", project: project.id }, "pulled");
      showInboxToast({ text: pullSentence(project.name, r.outcome), error: r.outcome.status === "failed" });
    } catch (e) {
      showInboxToast({ text: `Couldn't pull ${project.name}: ${e instanceof Error ? e.message : String(e)}`, error: true });
    }
  };
  const items: (MenuItem | false)[] = [
    !!startNew && !project.clone_status && !readOnly && { label: "New agent here", icon: <Plus />, disabled: !canRunAgents(machine), onSelect: () => startNew(project.id) },
    // Online but nothing to run an agent with: the step that fixes it, right under.
    !readOnly && !!machine && (setup.state === "none" || setup.state === "login") && {
      label: setup.state === "none" ? `Set up a provider on ${machine.name}…` : `Log in to a provider on ${machine.name}…`,
      icon: <KeyRound />,
      onSelect: () => openMachineSettings(machine.id, "Providers"),
    },
    !!services && !readOnly && !!project.repo && { label: "Run on another machine or a sandbox…", icon: <Cloud />, onSelect: () => openProjectDialog({ kind: "place", repo: project.repo!, name: project.name }) },
    !!focusProject && { label: "Focus on this project only", icon: <Focus />, onSelect: () => focusProject(project.id) },
    !!canvas.keep && { label: kept ? "Unpin from the canvas" : "Pin to the canvas", icon: kept ? <PinOff /> : <Pin />, onSelect: () => canvas.keep?.(project.id, !kept) },
    !readOnly && !!project.git?.remote && { label: "Pull", icon: <ArrowDownToLine />, disabled: !online, onSelect: () => void pull() },
    !!project.repo && !demo && { label: "Open in roll code", icon: <ArrowUpRight />, onSelect: () => window.location.assign(`/${project.repo!.owner}/${project.repo!.repo}`) },
    { label: "Settings", icon: <Settings2 />, onSelect: () => setAgentsView({ kind: "settings", target: `p:${project.id}` }) },
    shelved > 0 && { label: `Settled and archived (${shelved})`, icon: <Archive />, onSelect: () => openShelf(project.id) },
    !!opts.remove && !readOnly && { label: "Remove from roll", confirm: "Remove? (the folder stays)", icon: <Trash2 />, danger: true, disabled: !online || project.clone_status?.status === "cloning", onSelect: opts.remove },
  ];
  return items.filter((i): i is MenuItem => !!i);
}

/** `projectActions` for a component. */
export function useProjectActions(project: Project, opts: { remove?: () => void } = {}): MenuItem[] {
  const ctx = useAgents();
  const canvas = useCanvasProjects();
  return projectActions({ ...ctx, canvas }, project, opts);
}

/** The page's project dialogs (add a project, put a repo on a machine, rename a machine, copy a sandbox, its disk); mount once. */
export function ProjectDialogs() {
  const { client } = useAgents();
  // Back from connecting GitHub: the add-project dialog that went there, open again.
  useEffect(() => reopenAfterGithub((machine) => openProjectDialog({ kind: "add", machine })), []);
  // Kept while it animates shut; each opening starts fresh (its own key).
  const kept = useKept(useProjectDialog());
  const shown = kept.value;
  if (!shown) return null;
  if (shown.kind === "add") return <AddProjectDialog key={kept.key} open={kept.open} onExited={kept.onExited} machine={shown.machine} onClose={closeProjectDialog} />;
  if (shown.kind === "rename") {
    const machine = client.data.machines.get(shown.machine)?.value;
    return machine ? <RenameMachineDialog key={kept.key} machine={machine} open={kept.open} onExited={kept.onExited} /> : null;
  }
  if (shown.kind === "copy") {
    const machine = client.data.machines.get(shown.machine)?.value;
    return machine ? <CopySandboxDialog key={kept.key} machine={machine} open={kept.open} onExited={kept.onExited} /> : null;
  }
  if (shown.kind === "space") {
    const machine = client.data.machines.get(shown.machine)?.value;
    return machine ? <FreeSpaceDialog key={kept.key} machine={machine} open={kept.open} onExited={kept.onExited} /> : null;
  }
  if (shown.kind === "disk") {
    const machine = client.data.machines.get(shown.machine)?.value;
    return machine ? <DiskDialog key={kept.key} machine={machine} open={kept.open} onExited={kept.onExited} /> : null;
  }
  const { repo, name } = shown;
  return (
    <Dialog key={kept.key} open={kept.open} onExited={kept.onExited} onClose={closeProjectDialog} title={`Run ${name} on…`} lead={`${repo.owner}/${repo.repo} is cloned onto the machine you pick, ready for an agent: one you have, or a sandbox roll runs for you.`}>
      <PlaceRepo repo={repo} name={name} />
    </Dialog>
  );
}

type Phase =
  | { at: "choose" }
  | { at: "rent" }
  | { at: "renting" }
  | { at: "starting"; machine: Machine; since: number }
  | { at: "cloning"; machine: Machine; since: number }
  /** `there`: it had the project already (nothing ran). */
  | { at: "ready"; machine: Machine; project: string; there?: boolean }
  | { at: "failed"; error: string; step: number; machine?: Machine };

/** How long a new sandbox has to say hello before the clone is given up on. */
export const CONNECT_WAIT_MS = 3 * 60_000;

/** The project with this repo on a machine, if it has one. */
function projectWith(data: AgentsData, machine: string, repo: RepoRef): string | undefined {
  for (const r of data.projects.values()) if (r.machine === machine && r.value.repo?.owner === repo.owner && r.value.repo.repo === repo.repo) return r.value.id;
  return undefined;
}

/** Whether a machine is connected now, following the stream. */
function useOnline(machine: string | undefined): boolean {
  const { client } = useAgents();
  return useSyncExternalStore(
    client.subscribe,
    () => !!machine && !!client.data.machines.get(machine)?.value.online,
    () => false,
  );
}

function PlaceRepo({ repo, name }: { repo: RepoRef; name: string }) {
  const { client, owner, services, sandboxes, startNew } = useAgents();
  const list = sandboxes?.list ?? null;
  // The Development machine first (docs/code/agents.md, "Roles"), then by role; a pick still chooses.
  const dev = roleMachine(client.data, "development");
  const machines = [...client.data.machines.values()].map((r) => r.value).filter((m) => reachable(m)).sort((a, b) => Number(b.id === dev?.id) - Number(a.id === dev?.id) || Number(b.online) - Number(a.online) || a.name.localeCompare(b.name));
  const groups = groupByRole(machines);
  const [size, setSize] = useState<string | null>(null);
  const [sbName, setSbName] = useState(`${name}-sandbox`);
  // Nothing to pick from: straight to renting one.
  const [phase, setPhase] = useState<Phase>(() => ({ at: machines.length ? "choose" : "rent" }));
  // Which kind of run it is: a rented sandbox has a step more.
  const [rented, setRented] = useState(false);
  // The clone's idempotency key: a retry after a timeout gets the daemon's receipt.
  const cloneId = useRef<string | null>(null);
  const added = useAddedProject(phase.at === "ready" ? phase.project : null);
  const chosen = list?.sizes.find((s) => s.name === size) ?? list?.sizes[0];
  const full = list ? list.sandboxes.length >= list.max : false;
  const target = "machine" in phase ? phase.machine : undefined;
  const online = useOnline(target?.id);

  // Waits for the daemon's hello, then clones; closing the dialog stops waiting (the sandbox stays).
  const alive = useRef(true);
  const stopWait = useRef<() => void>(() => {});
  useEffect(() => {
    // Set again on every mount (development mounts twice).
    alive.current = true;
    return () => {
      alive.current = false;
      stopWait.current();
    };
  }, []);
  const show = (p: Phase) => alive.current && setPhase(p);
  // On a machine that isn't up, the command wakes it and the relay holds it until it is.
  // A failure is the wake's (it never came up) or the clone's.
  const clone = async (m: Machine, step?: number) => {
    show({ at: "cloning", machine: m, since: Date.now() });
    try {
      const reply = await client.send(m.id, { type: "project.add", path: "", background: true, clone: { owner: repo.owner, repo: repo.repo } }, cloneId.current ??= commandId());
      const created = expectOk<{ type: "created"; id: string }>(reply, "created");
      show({ at: "ready", machine: m, project: created.id });
    } catch (e) {
      const up = m.online || !!client.data.machines.get(m.id)?.value.online;
      show({ at: "failed", error: e instanceof Error ? e.message : String(e), step: step ?? (up && !m.online ? 1 : 0), machine: m });
    }
  };
  const pick = (m: Machine) => {
    const there = projectWith(client.data, m.id, repo);
    setRented(false);
    if (there) return setPhase({ at: "ready", machine: m, project: there, there: true });
    void clone(m);
  };
  const waitThenClone = (machine: string) => {
    let started = false;
    const check = () => {
      const m = client.data.machines.get(machine)?.value;
      if (started || !m?.online || !m.info) return;
      started = true;
      stop();
      void clone(m, 2);
    };
    const timer = setTimeout(() => {
      if (started) return;
      started = true;
      stop();
      show({ at: "failed", step: 1, error: "It hasn't connected to roll in 3 minutes, so roll can't clone into it yet. Keep waiting, or delete it. It isn't billed until it connects. If it comes up later, add the project from its card on the canvas.", machine: client.data.machines.get(machine)?.value });
    }, CONNECT_WAIT_MS);
    const off = client.subscribe(check);
    const stop = () => {
      off();
      clearTimeout(timer);
    };
    stopWait.current = stop;
    check();
  };

  // Each page gives way to the next, sliding; the dialog eases to fit each change.
  const page = (key: "choose" | "rent" | "progress", node: ReactNode) => (
    <SlidePages page={key} direction={key === "choose" ? -1 : 1}>
      {node}
    </SlidePages>
  );
  if (phase.at === "choose") {
    const from = list?.enabled && list.sizes.length ? formatHourly(list.sizes[0].hourly) : null;
    return page(
      "choose",
      <div className="space-y-3">
        {groups.map((g) => (
        <ul key={g.label || "all"} className="space-y-1" aria-label={g.label || "Your machines"}>
          {g.label && <li aria-hidden className="px-2 pt-1 text-[11.5px] font-medium text-subtle">{g.label}</li>}
          {g.machines.map((m) => {
            const has = !!projectWith(client.data, m.id, repo);
            const st = machineState(m);
            return (
              <li key={m.id}>
                <button type="button" onClick={() => pick(m)} className={choice}>
                  <MachineIcon machine={m} tile className="size-7" />
                  <span className="min-w-0 flex-1">
                    <span className="block truncate text-[13px] font-[560] text-fg">{m.name}</span>
                    <span className="block truncate text-[11.5px] text-subtle">{has ? "Has it already: start an agent there" : st === "online" ? (m.sandbox ? "Sandbox" : (m.info ? osName(m.info.os) : "Online")) : `Sandbox, ${st}: cloning wakes it`}</span>
                  </span>
                  <ChevronRight className="size-3.5 shrink-0 text-subtle" />
                </button>
              </li>
            );
          })}
        </ul>
        ))}
        {services && (
          <button type="button" onClick={() => setPhase({ at: "rent" })} className={choice} disabled={!list?.enabled}>
            <span className="grid size-7 shrink-0 place-items-center rounded-lg border border-dashed border-line-2 text-muted">
              <Cloud className="size-3.5" />
            </span>
            <span className="min-w-0 flex-1">
              <span className="block text-[13px] font-[560] text-fg">Rent a new sandbox</span>
              <span className="block truncate text-[11.5px] text-subtle">{list && !list.enabled ? "Sandboxes aren't on for this roll server" : from ? `From ${from}, asleep while its agents are idle` : "A machine roll runs for you"}</span>
            </span>
            <ChevronRight className="size-3.5 shrink-0 text-subtle" />
          </button>
        )}
      </div>,
    );
  }
  if (phase.at === "rent") {
    const back = machines.length > 0 && (
      <button type="button" onClick={() => setPhase({ at: "choose" })} className="-ml-1 inline-flex items-center gap-1 rounded-md px-1 py-0.5 text-[12px] text-subtle transition-colors hover:text-fg">
        <ChevronLeft className="size-3.5" /> Your machines
      </button>
    );
    if (!services || !list)
      return page(
        "rent",
        <div className="space-y-2">
          {back}
          {sandboxes?.error ? <SandboxesProblem error={sandboxes.error} onRetry={sandboxes.reload} /> : <p className="text-[12.5px] text-subtle">{list === null && services ? <span className="shimmer">Loading sizes…</span> : "Only the owner can rent sandboxes."}</p>}
        </div>,
      );
    if (!list.enabled)
      return page(
        "rent",
        <div className="space-y-2">
          {back}
          <p className="text-[12.5px] text-muted">Sandboxes aren&apos;t on for this roll server.</p>
        </div>,
      );
    return page(
      "rent",
      <form
        className="flex flex-col gap-3"
        onSubmit={async (e) => {
          e.preventDefault();
          if (!chosen) return;
          setRented(true);
          setPhase({ at: "renting" });
          try {
            const home = sandboxProjectFor(workspaceState().projects, owner, repo);
            const r = await services.sandboxes.create(owner, { name: sbName.trim() || undefined, size: chosen.name, ...(home && { project: home }) });
            client.enqueue({ type: "machine", cursor: 0, machine: r.machine });
            sandboxes?.reload();
            setPhase({ at: "starting", machine: r.machine, since: Date.now() });
            waitThenClone(r.machine.id);
          } catch (err) {
            setPhase({ at: "failed", step: 0, error: err instanceof Error ? err.message : String(err) });
          }
        }}
      >
        {back}
        <SandboxSizePicker
          sizes={list.sizes}
          value={chosen?.name ?? null}
          onChange={setSize}
          aside={
            !list.unlimited && (
              <span className="text-[11.5px] text-subtle">
                {list.sandboxes.length} of {list.max} in use
              </span>
            )
          }
        />
        <input value={sbName} onChange={(e) => setSbName(e.target.value)} placeholder="Name (optional)" aria-label="Sandbox name" className={`${input} w-full`} />
        {chosen && (
          <SandboxCheckout size={chosen} freeGb={list.asleep_free_gb}>
            <button type="submit" className={`${primary} shrink-0`} disabled={full}>
              Rent and clone
            </button>
          </SandboxCheckout>
        )}
        {full && <p className="text-[12px] text-muted">You have as many sandboxes as you can. Delete one to rent another.</p>}
      </form>,
    );
  }

  // The steps: renting one is rent, start, clone; an existing machine is wake (if it isn't up), clone.
  const machineName = target?.name ?? (sbName.trim() || "the sandbox");
  const labels = rented
    ? [`Rent a ${chosen?.name ?? "new"} sandbox`, `Start ${machineName}`, `Clone ${repo.owner}/${repo.repo}`]
    : target && !target.online
      ? [`Wake ${machineName}`, `Clone ${repo.owner}/${repo.repo}`]
      : [`Clone ${repo.owner}/${repo.repo}`];
  // Which step it's on (labels.length: all done); a failure stops on its own step.
  const cloneStep = labels.length - 1;
  const checkout = phase.at === "ready" ? (added ? added.clone_status : { status: "cloning" as const, progress: null }) : undefined;
  if (checkout) labels[cloneStep] = cloneLabel(checkout);
  const step =
    phase.at === "renting" ? 0 : phase.at === "starting" ? 1 : phase.at === "cloning" ? (!rented && labels.length === 2 && !online ? 0 : cloneStep) : phase.at === "ready" ? (checkout ? cloneStep : labels.length) : Math.min(phase.step, cloneStep);
  const stateOf = (i: number): StepState => (i < step ? "done" : i > step ? "next" : phase.at === "failed" || checkout?.status === "failed" ? "failed" : "now");
  const since = phase.at === "starting" || phase.at === "cloning" ? phase.since : undefined;
  const ready = phase.at === "ready" && !checkout ? phase : null;
  const loggedIn = ready?.machine && client.data.machines.get(ready.machine.id)?.value.info?.providers.some((p) => p.installed && p.auth === "ready");
  return page(
    "progress",
    <div className="space-y-4">
      {!ready?.there && <Steps steps={labels.map((label, i) => ({ label, state: stateOf(i), since: i === step ? since : undefined }))} />}
      {phase.at === "failed" && (
        <p role="alert" className="fade-in text-[12.5px] text-danger">
          {phase.error}
        </p>
      )}
      {/* It never connected: wait on, or delete it (it was a dead end). */}
      {phase.at === "failed" && rented && phase.step === 1 && phase.machine && (
        <NotConnected
          machine={phase.machine}
          onWait={() => {
            setPhase({ at: "starting", machine: phase.machine!, since: Date.now() });
            waitThenClone(phase.machine!.id);
          }}
        />
      )}
      {phase.at === "failed" && !rented && phase.machine && (
        <div className="flex items-center gap-2">
          <button type="button" className={primary} autoFocus onClick={() => pick(phase.machine!)}>
            Try again
          </button>
          {machines.length > 1 && (
            <button type="button" className={btn} onClick={() => setPhase({ at: "choose" })}>
              Pick another
            </button>
          )}
        </div>
      )}
      {phase.at === "ready" && checkout?.status === "failed" && (
        <button type="button" className={primary} onClick={() => {
          cloneId.current = null;
          void clone(phase.machine);
        }}>Try again</button>
      )}
      {ready && (
        <div className="fade-in space-y-3">
          <p className="text-[12.5px] text-muted">
            {name} is {ready.there ? "already" : "ready"} on {ready.machine.name}.{!loggedIn && " Log in to a provider on its card to start working there."}
          </p>
          <div className="flex items-center gap-2">
            {startNew && (
              <button
                type="button"
                autoFocus
                className={primary}
                onClick={() => {
                  closeProjectDialog();
                  startNew(ready.project);
                }}
              >
                <Plus className="size-3.5" /> Start an agent
              </button>
            )}
            <button
              type="button"
              className={btn}
              onClick={() => {
                closeProjectDialog();
                setAgentsView({ kind: "settings", target: `p:${ready.project}` });
              }}
            >
              Open settings
            </button>
          </div>
        </div>
      )}
    </div>,
  );
}

const choice =
  "flex w-full items-center gap-3 rounded-xl border border-line bg-panel px-3 py-2.5 text-left transition-colors duration-150 hover:border-line-2 hover:bg-fg/[0.04] disabled:pointer-events-none disabled:opacity-50";

/** A rented sandbox that didn't connect: keep waiting, or delete it. */
function NotConnected({ machine, onWait }: { machine: Machine; onWait: () => void }) {
  const { owner, services, sandboxes } = useAgents();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const sb = sandboxes?.byMachine.get(machine.id);
  return (
    <div className="space-y-2">
      <div className="flex items-center gap-2">
        <button type="button" className={primary} onClick={onWait} autoFocus>
          Keep waiting
        </button>
        {services && sb && (
          <button
            type="button"
            className={btn}
            disabled={busy}
            onClick={async () => {
              setBusy(true);
              setError(null);
              try {
                await services.sandboxes.remove(owner, sb.id);
                sandboxes?.reload();
                closeProjectDialog();
              } catch (e) {
                setError(e instanceof Error ? e.message : String(e));
                setBusy(false);
              }
            }}
          >
            {busy ? <span className="shimmer">Deleting…</span> : `Delete ${machine.name}`}
          </button>
        )}
      </div>
      {error && <p className="text-[12px] text-danger">{error}</p>}
    </div>
  );
}

export type StepState = "done" | "now" | "next" | "failed";

/** A short list of steps as they happen: done ticks, the current one shimmering with its time, the rest quiet. */
export function Steps({ steps }: { steps: { label: ReactNode; state: StepState; since?: number }[] }) {
  return (
    <ol className="space-y-2" aria-label="Progress">
      {steps.map((s, i) => (
        <li key={i} className="flex items-center gap-2.5 text-[13px]" aria-current={s.state === "now" ? "step" : undefined}>
          <span
            aria-hidden
            className={`grid size-4 shrink-0 place-items-center rounded-full border transition-colors duration-200 ${
              s.state === "done" ? "border-ok/60 bg-ok/15 text-ok" : s.state === "now" ? "border-accent/60" : s.state === "failed" ? "border-danger/60 bg-danger/15" : "border-line-2"
            }`}
          >
            {s.state === "done" ? <Check className="size-2.5" strokeWidth={2.5} /> : s.state === "now" ? <span className="size-1.5 animate-pulse rounded-full bg-accent motion-reduce:animate-none" /> : null}
          </span>
          <span className={s.state === "now" ? "shimmer" : s.state === "next" ? "text-subtle" : s.state === "failed" ? "text-danger" : "text-muted"}>{s.label}</span>
          {s.state === "now" && s.since !== undefined && <Elapsed since={s.since} />}
          <span className="sr-only">{s.state === "done" ? "done" : s.state === "now" ? "in progress" : s.state === "failed" ? "failed" : "next"}</span>
        </li>
      ))}
    </ol>
  );
}

function Elapsed({ since }: { since: number }) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, []);
  const s = Math.max(0, Math.round((now - since) / 1000));
  return <span className="ml-auto font-mono text-[11px] text-subtle tabular-nums">{s < 60 ? `${s}s` : `${Math.floor(s / 60)}m ${s % 60}s`}</span>;
}
