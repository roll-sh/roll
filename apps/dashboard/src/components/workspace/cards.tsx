import { Check, Copy, KeyRound, LoaderCircle, Lock, Plus } from "lucide-react";
import { useState, type ReactNode } from "react";
import type { Environment } from "@/lib/secrets-api";
import { KIND_BLURB, KIND_LABEL, metered, usd, type ResourceState, type ResourceView } from "@/lib/workspace-resources";
import type { Staged } from "@/lib/workspace-store";
import { KindTile } from "./kind";
import { copyPlain } from "@/lib/clipboard";

const DOT: Record<ResourceState, string> = {
  online: "bg-ok",
  idle: "bg-subtle",
  starting: "bg-accent animate-pulse motion-reduce:animate-none",
  missing: "bg-danger",
  failed: "bg-danger",
};

/** A card's frame: its border says staged, selected or at rest. */
function Frame({ tone, children }: { tone: "rest" | "selected" | "staged" | "failed"; children: ReactNode }) {
  const border = {
    rest: "border-line-2 group-hover:border-line-3",
    selected: "border-accent/70",
    staged: "border-dashed border-accent/60 bg-sheet/80",
    failed: "border-dashed border-danger/60 bg-sheet/80",
  }[tone];
  return (
    <div className={`flex h-full flex-col rounded-xl border bg-sheet shadow-card inset-shadow-highlight transition-[border-color,box-shadow] duration-150 group-hover:shadow-card-hover group-data-[dragging]:shadow-card-hover ${border}`}>
      {children}
    </div>
  );
}

function Head({ tile, name, sub, action }: { tile: ReactNode; name: string; sub: ReactNode; action?: ReactNode }) {
  return (
    <div className="flex items-start gap-2.5 px-3 pt-3">
      {tile}
      <div className="min-w-0 flex-1 leading-tight">
        <div title={name} className="truncate text-[13px] font-semibold tracking-[-0.015em]">{name}</div>
        <div className="mt-0.5 truncate font-mono text-[10.5px] text-muted">{sub}</div>
      </div>
      {action}
    </div>
  );
}

const Foot = ({ children }: { children: ReactNode }) => <div className="flex items-center gap-1.5 border-t border-line px-3 py-1.5 text-[11px] whitespace-nowrap text-muted">{children}</div>;

/** The card's figures: a small label over a mono value, three across. */
function Stats({ stats }: { stats: [string, string][] }) {
  return (
    <dl className="mt-auto grid grid-cols-3 gap-2 px-3 pb-2.5">
      {stats.slice(0, 3).map(([k, v]) => (
        <div key={k} className="min-w-0">
          <dt className="truncate text-[10px] text-subtle">{k}</dt>
          <dd title={v} className="truncate font-mono text-[11px]">{v}</dd>
        </div>
      ))}
    </dl>
  );
}

/** Copies how to reach the resource (with its secret), without opening the card. */
function CopyConnect({ view }: { view: ResourceView }) {
  const [done, setDone] = useState(false);
  return (
    <button
      type="button"
      onClick={() =>
        copyPlain(view.copy ?? view.connect!).then(() => {
          setDone(true);
          setTimeout(() => setDone(false), 1200);
        }, () => {})
      }
      aria-label={`Copy how to connect to ${view.name}`}
      title={view.connect}
      className="-mt-0.5 -mr-1 grid size-6 shrink-0 place-items-center rounded-md text-subtle opacity-0 transition-[opacity,color,background-color] duration-150 group-hover:opacity-100 hover:bg-fg/[0.06] hover:text-fg focus-visible:opacity-100"
    >
      {done ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />}
    </button>
  );
}

/** A placed resource: what it is and where, three figures, its state and this month's spend. */
export function ResourceCard({ view, spent, selected }: { view: ResourceView; spent: number | null | undefined; selected: boolean }) {
  const cost = metered(view.kind) && spent != null ? usd(spent) : null;
  return (
    <Frame tone={selected ? "selected" : "rest"}>
      <Head tile={<KindTile kind={view.kind} size={28} />} name={view.name} sub={view.sub} action={view.connect && view.state !== "missing" ? <CopyConnect view={view} /> : undefined} />
      {view.state === "missing" ? (
        <p className="mt-auto px-3 pb-2.5 text-[11px] leading-snug text-subtle">Deleted outside this project. Open it to take the card off.</p>
      ) : (
        <Stats stats={view.stats} />
      )}
      <Foot>
        <i className={`size-1.5 shrink-0 rounded-full ${DOT[view.state]}`} />
        <span className="truncate">
          {view.stateLabel}
          {view.note && <span className="font-mono text-[10.5px] text-subtle"> · {view.note}</span>}
          {!!view.toDeploy?.length && <span className="text-accent"> · changes to deploy</span>}
          {view.attached && <span className="text-subtle"> · {view.attached}</span>}
        </span>
        <span className="ml-auto shrink-0 pl-1 font-mono text-[10.5px] text-subtle" title={cost ? "This month so far" : undefined}>
          {cost ?? view.meta}
        </span>
      </Foot>
    </Frame>
  );
}

/** A resource that exists only here until Deploy makes it. */
export function StagedCard({ staged, onCreate }: { staged: Staged; /** Makes it now (it's only a card until then). */ onCreate?: () => void }) {
  return (
    <Frame tone={staged.phase === "failed" ? "failed" : "staged"}>
      <Head tile={<KindTile kind={staged.kind} size={28} />} name={staged.name} sub={KIND_BLURB[staged.kind]} />
      <Stats
        stats={[
          ["runs as", "serverless"],
          ["idle", "$0.00/h"],
          ["made", "not yet"],
        ]}
      />
      <Foot>
        {staged.phase === "creating" ? (
          <>
            <LoaderCircle className="size-3.5 animate-spin text-accent motion-reduce:animate-none" />
            Creating
          </>
        ) : staged.phase === "failed" ? (
          <>
            <i className="size-1.5 shrink-0 rounded-full bg-danger" />
            <span className="truncate text-danger" title={staged.error}>Failed · {staged.error}</span>
          </>
        ) : (
          <>
            <i className="size-1.5 shrink-0 rounded-full shadow-[inset_0_0_0_1.25px_var(--accent)]" />
            <span className="truncate">Not made yet</span>
            {onCreate && (
              <button type="button" onClick={onCreate} className="-my-1 -mr-1.5 ml-auto h-6 shrink-0 rounded-md bg-fg px-2 text-[11.5px] font-medium text-bg transition-opacity hover:opacity-90">
                Create
              </button>
            )}
          </>
        )}
      </Foot>
    </Frame>
  );
}

/** What the canvas knows of the project's secrets: its standard environments in order, and what's wrong. */
export interface SecretsSummary {
  envs: Environment[];
  /** Critical and serious findings open across the project. */
  serious: number;
}

/**
 * The project's secrets and variables, on its canvas: each environment a chip that opens it for
 * editing where it is, and Add for a new one. Never a value: counts and names only.
 */
export function SecretsCard({ summary, selected, onOpen, onAdd }: { summary: SecretsSummary; selected: boolean; onOpen: (env?: string) => void; onAdd: () => void }) {
  const total = summary.envs.reduce((n, e) => n + e.secrets, 0);
  // Three across, as a resource's figures are; a fourth environment and on are behind the card.
  const shown = summary.envs.slice(0, 3);
  const more = summary.envs.length - shown.length;
  return (
    <Frame tone={selected ? "selected" : "rest"}>
      <Head
        tile={
          <span className="grid size-7 shrink-0 place-items-center rounded-md border border-line-2 bg-raised text-fg inset-shadow-highlight">
            <KeyRound className="size-3.5" />
          </span>
        }
        name="Secrets"
        sub={total ? `${total} ${total === 1 ? "value" : "values"} · sealed` : "variables and secrets"}
        action={
          <button
            type="button"
            onClick={onAdd}
            aria-label="Add a secret"
            title="Add a secret"
            className="-mt-0.5 -mr-1 grid size-6 shrink-0 place-items-center rounded-md text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg"
          >
            <Plus className="size-3.5" />
          </button>
        }
      />
      <ul className="mt-auto grid grid-cols-3 gap-1 px-2 pb-1.5" aria-label="Environments">
        {shown.map((e) => (
          <li key={e.slug} className="min-w-0">
            <button
              type="button"
              onClick={() => onOpen(e.slug)}
              title={`Open ${e.name}: ${e.secrets} ${e.secrets === 1 ? "secret" : "secrets"}${e.protected ? ", protected" : ""}`}
              className="block w-full min-w-0 rounded-md px-1 py-1 text-left transition-colors hover:bg-fg/[0.06]"
            >
              <span className="flex items-center gap-1 text-[10px] text-subtle">
                {e.protected && <Lock className="size-2.5 shrink-0" aria-label="protected" />}
                <span className="truncate">{e.name}</span>
              </span>
              <span className="block truncate font-mono text-[11px]">{e.secrets}</span>
            </button>
          </li>
        ))}
      </ul>
      <Foot>
        <i className={`size-1.5 shrink-0 rounded-full ${summary.serious ? "bg-danger" : total ? "bg-ok" : "bg-subtle"}`} />
        <span className={`truncate ${summary.serious ? "text-danger" : ""}`}>{summary.serious ? `${summary.serious} to fix` : total ? "Nothing to fix" : "No secrets yet"}</span>
        {more > 0 && <span className="ml-auto shrink-0 pl-1 font-mono text-[10.5px] text-subtle">+{more} more</span>}
      </Foot>
    </Frame>
  );
}

/**
 * A card the canvas doesn't have yet, sketched where it would go (the empty project's start):
 * dashed and see-through at rest, filled in under the pointer. The board makes it a button.
 */
export function GhostCard({ tile, name, sub, hint, idle }: { tile: ReactNode; name: string; sub: string; hint: string; idle?: boolean }) {
  return (
    <div className="flex h-full flex-col rounded-xl border border-dashed border-line-3 bg-canvas/70 transition-[border-color,background-color,box-shadow] duration-150 group-hover:border-solid group-hover:border-accent/60 group-hover:bg-sheet group-hover:shadow-card-hover group-focus-visible:border-solid group-focus-visible:border-accent/60 group-focus-visible:bg-sheet">
      <div className="opacity-70 transition-opacity duration-150 group-hover:opacity-100 group-focus-visible:opacity-100">
        <Head tile={tile} name={name} sub={sub} />
      </div>
      <p className="mt-auto truncate px-3 pb-2.5 text-[11px] text-subtle">{hint}</p>
      <Foot>
        <Plus className="size-3.5 shrink-0 transition-colors duration-150 group-hover:text-accent group-focus-visible:text-accent" />
        <span className="transition-colors duration-150 group-hover:text-fg group-focus-visible:text-fg">Add</span>
        {idle && <span className="ml-auto shrink-0 pl-1 font-mono text-[10.5px] text-subtle">$0 idle</span>}
      </Foot>
    </div>
  );
}
