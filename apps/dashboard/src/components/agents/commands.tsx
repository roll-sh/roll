/**
 * The commands on a machine, on its card (docs/code/agents.md, "Canvas"): one row of a fixed height
 * says what runs now or ran last, and opens the list of them, each with its live terminal. They
 * aren't cards of their own (`foldCommands`): agents run several a minute on every sandbox, and the
 * canvas moved for each one.
 */

import { ChevronLeft, ChevronRight, Pin as PinIcon, SquareTerminal, Trash2 } from "lucide-react";
import { useEffect, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { machineState, type Machine, type Terminal } from "@/lib/agents-api";
import { commandName, commandOrder, commandState, commandTone } from "@/lib/agents-commands";
import { showInboxToast } from "./threads-sidebar";
import { ago } from "./shared";
import { TerminalView, useLastLine } from "./terminal";
import { Popover, PopoverPopup, PopoverTrigger } from "./ui/popover";
import { cn } from "./ui/cn";
import { Tip } from "./ui/tooltip";
import { useAgents } from "./use-agents";

/** The terminal somebody asked to see (a new one, a sign-in's, a link): its machine's card opens its list on it. */
let asked: string | null = null;
const listeners = new Set<() => void>();
export function showCommand(terminal: string | null) {
  asked = terminal;
  for (const f of listeners) f();
}
const subscribe = (f: () => void) => {
  listeners.add(f);
  return () => void listeners.delete(f);
};

/** Asleep or stopped, what was running on it waits; one that's out of touch for a moment (a restart) says what it last said. */
const isUp = (m: Machine) => !["asleep", "stopped"].includes(machineState(m));

/** The row says one thing at least this long: a command that takes a tenth of a second doesn't flash by. */
const DWELL_MS = 1200;

/** `value`, changing at most every `ms`: what it settles on always shows. */
function useSteady<T>(value: T, key: string, ms: number): T {
  const [shown, setShown] = useState({ value, key });
  const at = useRef(-Infinity);
  useEffect(() => {
    if (key === shown.key) return;
    const show = () => {
      at.current = performance.now();
      setShown({ value, key });
    };
    const wait = at.current + ms - performance.now();
    if (wait <= 0) return show();
    const t = setTimeout(show, wait);
    return () => clearTimeout(t);
    // The key says when the value is another one.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, shown.key, ms]);
  return shown.value;
}

/** `onPin`: puts one on the canvas as a card that stays (it's off the list then). */
export function CommandsRow({ machine, terminals, onPin }: { machine: Machine; terminals: readonly Terminal[]; onPin?: (terminal: string) => void }) {
  const [open, setOpen] = useState(false);
  const [at, setAt] = useState<string | null>(null);
  const want = useSyncExternalStore(subscribe, () => asked, () => null);
  const mine = want !== null && terminals.some((t) => t.id === want);
  useEffect(() => {
    if (!mine) return;
    setAt(want);
    setOpen(true);
    showCommand(null);
  }, [mine, want]);

  const close = () => {
    setOpen(false);
    setAt(null);
  };
  // The last one cleared or closed: nothing left to list.
  const none = !terminals.length;
  useEffect(() => {
    if (none) close();
  }, [none]);

  const list = commandOrder(terminals);
  const up = isUp(machine);
  const running = list.filter((t) => commandTone(t, up) === "running").length;
  const first = list[0];
  const now = first ? { name: commandName(first.title), title: first.title, tone: commandTone(first, up), state: running > 1 ? `${running} running` : commandState(first, up) } : null;
  const said = useSteady(now, now ? `${now.name}|${now.state}` : "", DWELL_MS);
  const live = said?.tone === "running";
  return (
    <Popover
      open={open}
      onOpenChange={(next, details) => {
        // Escape is the terminal's while somebody types in it (vim); ← goes back to the list, a click outside closes.
        if (!next && details.reason === "escape-key" && (details.event.target as Element | null)?.closest?.(".xterm")) return details.cancel();
        if (next) setOpen(true);
        else close();
      }}
    >
      <PopoverTrigger
        disabled={!list.length}
        render={
          <button
            type="button"
            data-nodrag
            data-commands
            aria-label={list.length ? `Commands on ${machine.name}: ${said?.name ?? ""}, ${said?.state ?? ""}` : `No commands on ${machine.name}`}
            title={said?.title}
            className="-mx-1.5 flex h-6 w-[calc(100%+0.75rem)] items-center gap-1.5 rounded-md px-1.5 text-left text-[11.5px] text-muted outline-none transition-colors duration-150 not-disabled:hover:bg-fg/[0.05] not-disabled:hover:text-fg focus-visible:ring-1 focus-visible:ring-accent/50 data-popup-open:bg-fg/[0.06] data-popup-open:text-fg"
          />
        }
      >
        <SquareTerminal className={cn("size-3.5 shrink-0", live ? "text-accent" : "text-subtle")} strokeWidth={1.5} aria-hidden />
        <span data-line className={cn("min-w-0 flex-1 truncate", said ? "font-mono text-[11px]" : "text-subtle")}>{said?.name ?? "No commands"}</span>
        {said && <span data-line className={cn("shrink-0 text-[11px] tabular-nums", said.tone === "failed" ? "text-danger" : live ? "text-accent" : "text-subtle")}>{said.state}</span>}
      </PopoverTrigger>
      <PopoverPopup side="bottom" align="start" sideOffset={6} className="w-[600px] flex-col overflow-hidden rounded-xl" aria-label={`Commands on ${machine.name}`} data-commands-list>
        <Commands
          machine={machine}
          list={list}
          at={at}
          setAt={setAt}
          onPin={
            onPin &&
            ((t) => {
              close();
              onPin(t);
            })
          }
        />
      </PopoverPopup>
    </Popover>
  );
}

function Commands({ machine, list, at, setAt, onPin }: { machine: Machine; list: readonly Terminal[]; at: string | null; setAt: (id: string | null) => void; onPin?: (terminal: string) => void }) {
  const { client, readOnly } = useAgents();
  const shown = at ? list.find((t) => t.id === at) : undefined;
  const done = list.filter((t) => t.status === "exited");
  const close = async (which: readonly Terminal[]) => {
    const failed = (await Promise.allSettled(which.map((t) => client.run(machine.id, { type: "terminal.close", terminal: t.id })))).filter((r) => r.status === "rejected");
    if (failed.length) showInboxToast({ text: `Couldn't close ${which.length === 1 ? "the terminal" : `${failed.length} of ${which.length} terminals`}: ${failed[0].reason instanceof Error ? failed[0].reason.message : String(failed[0].reason)}`, error: true });
  };
  const tools = (t: Terminal) => (
    <>
      {onPin && (
        <Icon label="Pin to the canvas" onClick={() => onPin(t.id)}>
          <PinIcon />
        </Icon>
      )}
      {!readOnly && (
        <Icon label={t.status === "exited" ? "Remove it from the list" : "Close the terminal (ends its session)"} onClick={() => void close([t])}>
          <Trash2 />
        </Icon>
      )}
    </>
  );
  if (shown)
    return (
      <>
        <header className="flex h-10 shrink-0 items-center gap-2 border-b border-line pr-1.5 pl-1.5 text-[12px]">
          <Icon label={`All commands on ${machine.name}`} onClick={() => setAt(null)}>
            <ChevronLeft />
          </Icon>
          <span className="min-w-0 flex-1 truncate font-mono" title={shown.title}>{commandName(shown.title)}</span>
          <span className={cn("shrink-0 text-[11.5px]", commandTone(shown) === "failed" ? "text-danger" : commandTone(shown, isUp(machine)) === "running" ? "text-accent" : "text-subtle")}>{commandState(shown, isUp(machine))}</span>
          <span className="flex shrink-0">{tools(shown)}</span>
        </header>
        <TerminalView key={shown.id} terminal={shown} machine={machine} bare autoFocus className="h-[360px] max-h-[calc(var(--available-height)-2.5rem)]" />
      </>
    );
  return (
    <>
      <header className="flex h-10 shrink-0 items-center gap-2 border-b border-line pr-2 pl-3.5 text-[12.5px]">
        <span className="min-w-0 flex-1 truncate font-medium">
          Commands on {machine.name} <span className="font-mono text-[11.5px] font-normal text-subtle tabular-nums">{list.length}</span>
        </span>
        {!readOnly && done.length > 0 && (
          <button type="button" onClick={() => void close(done)} className="h-7 rounded-md px-2 text-[12px] text-muted transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg">
            Clear finished
          </button>
        )}
      </header>
      <ul className="max-h-[340px] min-h-0 overflow-y-auto overscroll-contain p-1">
        {list.slice(0, LISTED).map((t) => (
          <CommandItem key={t.id} terminal={t} machine={machine} onOpen={() => setAt(t.id)} tools={tools(t)} />
        ))}
      </ul>
      {list.length > LISTED && <p className="border-t border-line px-3.5 py-2 text-[11.5px] text-subtle">The newest {LISTED} of {list.length}.</p>}
    </>
  );
}

/** Commands listed at most: each asks its machine for its last line. */
const LISTED = 40;

function CommandItem({ terminal: t, machine, onOpen, tools }: { terminal: Terminal; machine: Machine; onOpen: () => void; tools: ReactNode }) {
  const line = useLastLine(t, machine);
  const tone = commandTone(t, isUp(machine));
  const state = commandState(t, isUp(machine));
  return (
    <li className="group/row relative flex items-center rounded-lg hover:bg-fg/[0.06] focus-within:bg-fg/[0.06]">
      <button type="button" onClick={onOpen} aria-label={`Open ${commandName(t.title)}, ${state}`} title={t.title} className="flex min-w-0 flex-1 items-center gap-2.5 rounded-lg px-2.5 py-2 text-left outline-none focus-visible:ring-1 focus-visible:ring-accent/50">
        <span aria-hidden className={cn("size-1.5 shrink-0 rounded-full", tone === "running" ? "bg-accent" : tone === "failed" ? "bg-danger" : "bg-subtle/60")} />
        <span className="min-w-0 flex-1">
          <span className="block truncate font-mono text-[12px]">{commandName(t.title)}</span>
          <span className="block truncate font-mono text-[11px] text-subtle">{line || t.cwd}</span>
        </span>
        <span className="shrink-0 text-right text-[11.5px]">
          <span className={cn("block", tone === "failed" ? "text-danger" : tone === "running" ? "text-accent" : "text-muted")}>{state}</span>
          <span className="block text-[11px] text-subtle tabular-nums">{ago(t.created_at)}</span>
        </span>
        <ChevronRight className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} aria-hidden />
      </button>
      <span className="flex shrink-0 pr-1.5 opacity-0 transition-opacity duration-150 group-focus-within/row:opacity-100 group-hover/row:opacity-100 [@media(hover:none)]:opacity-100">{tools}</span>
    </li>
  );
}

function Icon({ label, onClick, children }: { label: string; onClick: () => void; children: ReactNode }) {
  return (
    <Tip label={label}>
      <button type="button" aria-label={label} onClick={onClick} className="grid size-7 place-items-center rounded-md text-muted transition-colors duration-150 hover:bg-fg/[0.08] hover:text-fg [&>svg]:size-3.5 [&>svg]:stroke-[1.75]">
        {children}
      </button>
    </Tip>
  );
}
