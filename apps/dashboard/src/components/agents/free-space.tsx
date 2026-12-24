/**
 * Room on a sandbox's disk (docs/code/agents.md, "Room on the disk"): what its tools can make again,
 * with how much each takes, and the ones picked go. Builds and downloads are picked from the start;
 * installed packages aren't, as a project doesn't run without them. What's in use can't be picked.
 */

import { useEffect, useState } from "react";
import type { DiskItem, DiskKind, Machine, Reply } from "@/lib/agents-api";
import { closeProjectDialog } from "@/lib/agents-project-dialogs";
import { formatBytes } from "@/lib/roll-api";
import { btn, primary } from "../ui";
import { Dialog } from "./ui/dialog";
import { cn } from "./ui/cn";
import { useAgents } from "./use-agents";

type Found = Extract<Reply, { type: "disk_found" }>;
type Cleared = Extract<Reply, { type: "disk_cleared" }>;

const KIND: Record<DiskKind, { name: string; after: string }> = {
  build: { name: "Build files", after: "The next build takes longer" },
  packages: { name: "Installed packages", after: "Install them again before you run the project" },
  downloads: { name: "Downloaded packages", after: "Downloaded again when needed" },
};

const free = (items: DiskItem[]) => items.reduce((n, i) => n + i.bytes, 0);

export function FreeSpaceDialog({ machine, open, onExited }: { machine: Machine; open: boolean; onExited?: () => void }) {
  const { client } = useAgents();
  const [found, setFound] = useState<Found | null>(null);
  const [picked, setPicked] = useState<ReadonlySet<string>>(new Set());
  const [cleared, setCleared] = useState<Cleared | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [look, setLook] = useState(0);

  useEffect(() => {
    let gone = false;
    setError(null);
    client
      .run<Found>(machine.id, { type: "disk.look" }, "disk_found")
      .then((r) => {
        if (gone) return;
        setFound(r);
        setPicked(new Set(r.items.filter((i) => !i.in_use && i.kind !== "packages").map((i) => i.path)));
      })
      .catch((e: unknown) => !gone && setError(e instanceof Error ? e.message : String(e)));
    return () => {
      gone = true;
    };
  }, [client, machine.id, look]);

  const items = found?.items ?? [];
  const chosen = items.filter((i) => picked.has(i.path));
  const clear = async () => {
    setBusy(true);
    setError(null);
    try {
      setCleared(await client.run<Cleared>(machine.id, { type: "disk.clear", paths: chosen.map((i) => i.path) }, "disk_cleared"));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  const done = cleared || (found && !items.length);

  return (
    <Dialog
      open={open}
      onExited={onExited}
      onClose={closeProjectDialog}
      busy={busy}
      title={cleared ? (cleared.more ? "Still clearing" : `${formatBytes(cleared.freed)} freed`) : `Free up space on ${machine.name}`}
      lead={cleared ? undefined : "All of this can be made again. Your code and files aren't touched."}
      footer={
        done ? (
          <button type="button" className={primary} onClick={closeProjectDialog}>
            Done
          </button>
        ) : (
          <>
            <button type="button" className={btn} disabled={busy} onClick={closeProjectDialog}>
              Cancel
            </button>
            {error && !found ? (
              <button type="button" className={primary} onClick={() => setLook((n) => n + 1)}>
                Try again
              </button>
            ) : (
              <button type="button" className={primary} disabled={busy || !chosen.length} onClick={() => void clear()}>
                {busy ? <span className="shimmer">Clearing…</span> : chosen.length ? `Free ${formatBytes(free(chosen))}` : "Free up space"}
              </button>
            )}
          </>
        )
      }
    >
      {cleared ? (
        <div className="space-y-1 text-[13px] text-muted" role="status">
          {cleared.more && <p>{formatBytes(cleared.freed)} freed so far. It goes on by itself; you can close this.</p>}
          {!!cleared.kept?.length && <p>{cleared.kept.length === 1 ? "One folder stayed: something started using it." : `${cleared.kept.length} folders stayed: something started using them.`}</p>}
          {!cleared.more && !cleared.kept?.length && <p>{machine.name} has room again.</p>}
        </div>
      ) : !found ? (
        !error && <p className="shimmer py-2 text-[13px]" role="status">Looking for what can go…</p>
      ) : !items.length ? (
        <p className="text-[13px] text-muted">Nothing here can be made again. To get more room, delete files you don&apos;t need.</p>
      ) : (
        <ul className="-mx-2 space-y-0.5" aria-label="What can go">
          {items.map((i) => (
            <Row
              key={i.path}
              item={i}
              home={machine.info?.home}
              checked={picked.has(i.path)}
              disabled={busy || !!i.in_use}
              onChange={(on) =>
                setPicked((s) => {
                  const n = new Set(s);
                  if (on) n.add(i.path);
                  else n.delete(i.path);
                  return n;
                })
              }
            />
          ))}
        </ul>
      )}
      {found?.partial && !cleared && <p className="mt-2 text-[12px] text-subtle">It&apos;s a big disk: there may be more. Look again afterwards.</p>}
      {error && (
        <p role="alert" className="mt-2 text-[12px] text-danger">
          {error}
        </p>
      )}
    </Dialog>
  );
}

function Row({ item, home, checked, disabled, onChange }: { item: DiskItem; home?: string; checked: boolean; disabled: boolean; onChange: (on: boolean) => void }) {
  const kind = KIND[item.kind];
  const path = home && item.path.startsWith(`${home}/`) ? `~${item.path.slice(home.length)}` : item.path;
  return (
    <li>
      <label className={cn("flex items-start gap-3 rounded-lg px-2 py-2", disabled ? "cursor-default" : "cursor-pointer transition-colors duration-150 hover:bg-fg/[0.04]")}>
        <input type="checkbox" checked={checked} disabled={disabled} onChange={(e) => onChange(e.target.checked)} className="mt-[3px] size-3.5 shrink-0 accent-[var(--accent)]" aria-label={`${kind.name}, ${path}`} />
        <span className={cn("min-w-0 flex-1", item.in_use && "opacity-60")}>
          <span className="flex items-baseline justify-between gap-3 text-[13px]">
            <span className="font-[510]">{kind.name}</span>
            <span className="shrink-0 font-mono text-[12px] tabular-nums">{formatBytes(item.bytes)}</span>
          </span>
          <span className="block truncate font-mono text-[11.5px] text-subtle" title={item.path}>
            {path}
          </span>
          <span className="block text-[11.5px] text-subtle">{item.in_use ? "In use right now" : kind.after}</span>
        </span>
      </label>
    </li>
  );
}
