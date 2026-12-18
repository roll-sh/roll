import { useState, type ReactNode } from "react";
import { Switch } from "@/components/ui";
import type { BotPatch, BotPlatformInput, BotRow } from "@/lib/bots-api";
import { productWord } from "@/lib/bot-reach";
import { useWorkspace } from "@/lib/workspace-store";
import { errorText } from "@/lib/error-text";

/**
 * What a bot may use of roll beside its repos (docs/code/bots.md §5.14), as three rows: on or off,
 * which products, which projects. Left alone it's everything the person can reach, and new
 * projects too; picking narrows it. Each pick applies at once.
 */
export function PlatformForm({ bot: b, canChange, onSave }: { bot: BotRow; canChange: boolean; onSave: (p: BotPatch) => Promise<void> }) {
  const p = b.platform;
  const ws = useWorkspace();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [more, setMore] = useState(false);
  const save = (platform: BotPlatformInput) => act(() => onSave({ platform }));
  const act = async (f: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await f();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const github = (
    <div className="flex items-center gap-4">
      <div className="min-w-0 flex-1">
        <p className="text-[13px]">Use my GitHub sign-in</p>
        <p className="text-[12px] text-subtle">{b.github_signin ? "It finds your repositories and asks before importing one." : "Off. It asks you to add repositories yourself."}</p>
      </div>
      <Switch checked={b.github_signin} disabled={!canChange || busy} onChange={(on) => void act(() => onSave({ github_signin: on }))} aria-label="Use my GitHub sign-in" />
    </div>
  );
  if (!p.available.length)
    return (
      <div className="space-y-5">
        {github}
        <p className="text-[12.5px] text-subtle">This roll runs nothing else a bot can use beside its repos.</p>
      </div>
    );

  const products = p.products ?? p.available;
  const toggleProduct = (x: string) => {
    const next = products.includes(x) ? products.filter((y) => y !== x) : [...products, x];
    void save({ products: next.length === p.available.length ? null : p.available.filter((y) => next.includes(y)) });
  };
  const projects = ws.projects;
  const picked = p.projects;
  // The last picked project stays on: turning it off would widen to every project, which is
  // "Every project"'s to do, said out loud.
  const last = (id: string) => picked?.length === 1 && picked[0] === id;
  const toggleProject = (id: string) => {
    if (last(id)) return;
    const was = picked ?? [];
    const next = was.includes(id) ? was.filter((y) => y !== id) : [...was, id];
    void save({ projects: next });
  };
  const shown = more ? projects : projects.slice(0, 8);
  const off = !canChange || busy;
  return (
    <div className="space-y-5">
      {github}
      <div className="flex items-center gap-4">
        <div className="min-w-0 flex-1">
          <p className="text-[13px]">Make what it needs</p>
          <p className="text-[12px] text-subtle">
            {p.enabled ? "Projects, services, databases: made as you, within what you can do. Deleting, production and passwords ask you first." : "Off. It works in its repos only."}
            {canChange ? "" : ` ${b.owner}'s admins change it.`}
          </p>
        </div>
        <Switch checked={p.enabled} disabled={off} onChange={(on) => void save({ enabled: on })} aria-label="Make what it needs" />
      </div>
      {p.enabled && (
        <>
          <Chips label="What" hint={p.products === null ? "Everything here" : null}>
            {p.available.map((x) => (
              <Chip key={x} on={products.includes(x)} disabled={off} onClick={() => toggleProduct(x)}>
                {productWord(x)}
              </Chip>
            ))}
          </Chips>
          <Chips label="Where" hint={picked === null ? "Every project you can reach, and new ones" : picked.length === 1 ? "Only this project" : `Only these ${picked.length}`}>
            <Chip on={picked === null} disabled={off || picked === null} onClick={() => void save({ projects: null })}>
              Every project
            </Chip>
            {shown.map((x) => (
              <Chip key={x.id} on={!!picked?.includes(x.id)} disabled={off || last(x.id)} title={last(x.id) ? "Its only project. Choose Every project to widen." : undefined} onClick={() => toggleProject(x.id)}>
                {x.name}
              </Chip>
            ))}
            {projects.length > shown.length && (
              <button type="button" onClick={() => setMore(true)} className="h-7 px-1.5 text-[12.5px] text-muted transition-colors hover:text-fg">
                {projects.length - shown.length} more
              </button>
            )}
          </Chips>
        </>
      )}
      {error && (
        <p role="alert" className="text-[12px] text-danger">
          {error}
        </p>
      )}
    </div>
  );
}

function Chips({ label, hint, children }: { label: string; hint: string | null; children: ReactNode }) {
  return (
    <div role="group" aria-label={label}>
      <p className="mb-2 flex items-baseline gap-2 text-[12.5px]">
        <span className="font-medium text-muted">{label}</span>
        {hint && <span className="text-[12px] text-subtle">{hint}</span>}
      </p>
      <div className="flex flex-wrap gap-1.5">{children}</div>
    </div>
  );
}

function Chip({ on, disabled, title, onClick, children }: { on: boolean; disabled: boolean; title?: string; onClick: () => void; children: ReactNode }) {
  return (
    <button
      type="button"
      aria-pressed={on}
      disabled={disabled}
      title={title}
      onClick={onClick}
      className={`inline-flex h-7 items-center rounded-full border px-2.5 text-[12.5px] transition-colors duration-150 outline-none focus-visible:ring-2 focus-visible:ring-accent/60 disabled:cursor-default max-sm:h-9 ${
        on ? "border-line-2 bg-fg/[0.07] text-fg" : "border-line text-muted hover:border-line-2 hover:text-fg"
      } ${disabled && !on ? "opacity-50" : ""}`}
    >
      {children}
    </button>
  );
}
