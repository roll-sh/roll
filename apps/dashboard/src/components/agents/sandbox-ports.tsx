import { ArrowUpRight, Copy, Globe, Lock, MoreHorizontal } from "lucide-react";
import { useSyncExternalStore } from "react";
import type { ListeningPort, Machine } from "@/lib/agents-api";
import { copyPlain } from "@/lib/copy-plain";
import { useAgents } from "./use-agents";
import { Menu } from "./menu";
import { showInboxToast } from "./threads-sidebar";

/** Ports a card names; the rest are in its "+3". */
const SHOWN = 4;

/** Where `port` of a sandbox opens; nothing where its server has no previews. */
export const portAddress = (machine: Machine, port: number) => machine.sandbox?.preview?.replace("{port}", String(port));

/**
 * What runs on a sandbox and opens in a browser (docs/code/agents.md, "Previews"): each port by its
 * program's name, a click away. Beside it is who else may open it: only the owner's people, until
 * someone shares that port with anyone who has the link. An asleep sandbox keeps the last ones it
 * said, and those shared: opening one wakes it.
 */
export function SandboxPorts({ machine }: { machine: Machine }) {
  const { client, owner, services, sandboxes, readOnly } = useAgents();
  const said = useSyncExternalStore((f) => client.onUsage(machine.id, f), () => client.usageOf(machine.id), () => undefined);
  const shared = machine.sandbox?.public_ports ?? [];
  const running = said?.ports ?? [];
  const ports: ListeningPort[] = machine.online ? running : [...running, ...shared.filter((p) => !running.some((r) => r.port === p)).map((port) => ({ port }))];
  if (!machine.sandbox?.preview || !ports.length) return null;
  const sb = sandboxes?.byMachine.get(machine.id);
  const share = async (port: number, to: boolean) => {
    try {
      await services!.sandboxes.sharePort(owner, sb!.id, port, to);
      const copied = to && (await copyPlain(portAddress(machine, port)!).then(() => true, () => false));
      showInboxToast({ text: to ? `Anyone with the link can open port ${port} now.${copied ? " Link copied." : ""}` : `Only your team can open port ${port} now.` });
    } catch (e) {
      showInboxToast({ text: `Couldn't change who opens port ${port}: ${e instanceof Error ? e.message : String(e)}`, error: true });
    }
  };
  const rest = ports.slice(SHOWN);
  return (
    <ul data-chips data-nodrag className="flex flex-wrap gap-1" aria-label={`Running on ${machine.name}`}>
      {ports.slice(0, SHOWN).map(({ port, name }) => {
        const open = shared.includes(port);
        const url = portAddress(machine, port)!;
        return (
          <li key={port} className="flex min-w-0 items-stretch rounded-md border border-line text-[11px] transition-colors duration-150 hover:border-line-2">
            <a href={url} target="_blank" rel="noopener" aria-label={`Open ${name ? `${name}, ` : ""}port ${port}`} title={`Open port ${port} in a new tab`} className="inline-flex min-w-0 items-center gap-1.5 rounded-l-md py-0.5 ps-1.5 pe-1 text-fg outline-none transition-colors duration-150 hover:bg-fg/[0.06] focus-visible:ring-1 focus-visible:ring-accent/60">
              {name && <span className="truncate">{name}</span>}
              <span className={`font-mono tabular-nums ${name ? "text-subtle" : ""}`}>{port}</span>
              <ArrowUpRight className="size-3 shrink-0 text-accent" strokeWidth={1.75} aria-hidden />
            </a>
            <Menu
              label={open ? `Port ${port} is public` : `Port ${port} is private`}
              triggerClassName="grid h-full w-5 place-items-center rounded-r-md border-s border-line text-subtle outline-none hover:bg-fg/[0.06]"
              trigger={open ? <Globe className="size-3 text-fg" strokeWidth={1.75} /> : <Lock className="size-3" strokeWidth={1.75} />}
              items={[
                { label: "Copy link", icon: <Copy />, onSelect: () => void copyPlain(url).then(() => showInboxToast({ text: "Link copied." }), () => showInboxToast({ text: `Couldn't copy. The link is ${url}`, error: true })) },
                !readOnly && !!services && !!sb && (open
                  ? { label: "Make private", icon: <Lock />, line: "Only your team can open it", onSelect: () => void share(port, false) }
                  : { label: "Make public", icon: <Globe />, line: "Anyone with the link can open it, and that wakes the sandbox", onSelect: () => void share(port, true) }),
              ]}
            />
          </li>
        );
      })}
      {rest.length > 0 && (
        <li className="flex">
          <Menu
            label={`${rest.length} more on ${machine.name}`}
            triggerClassName="inline-flex items-center rounded-md border border-line px-1.5 py-0.5 text-[11px] text-subtle outline-none"
            trigger={<MoreHorizontal className="size-3" />}
            items={rest.map(({ port, name }) => ({ label: name ? `${name} ${port}` : `Port ${port}`, icon: <ArrowUpRight />, onSelect: () => void window.open(portAddress(machine, port), "_blank", "noopener") }))}
          />
        </li>
      )}
    </ul>
  );
}
