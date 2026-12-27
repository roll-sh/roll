import { useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type KeyboardEvent, type ReactNode } from "react";
import { GitBranch, Moon, Plus, Power, RotateCcw, Search, Table2, Trash2 } from "lucide-react";
import { formatCount } from "@/lib/format-count";
import { formatBytes, type Branch } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { CopyButton } from "../copy";
import { Again, Still } from "../doing";
import { none } from "../numbers";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { Bar } from "../sql/bar";
import { dateAt } from "../trace";
import { Named } from "./branch-menu";
import { awake, kin, LaneMenu, momentOf, Naming, useNaming, type Kin } from "./branch-parts";
import { calledBranch, keptFrom, mainOf, notBack, parentOf, uriOf, useBill, useDb } from "./data";
import { differs } from "./differs";
import { useRunsOn } from "./holders";
import { useTables } from "./read";
import { cents, since } from "./words";
import "./branches.css";

const lists = new Intl.ListFormat("en-US");
/** With more than these one is found by typing. */
const FIND = 8;

/** Every branch, what it came from, what it takes and what can be done with it. The one that's chosen is the page's. */
export function Branches() {
  const { card, can } = useOpenCard();
  const { db, branch: selected, draft, setDraft, fresh } = useDb();
  const naming = useNaming();
  const bill = useBill(card.ref).value;
  const runs = useRunsOn();
  const [term, find] = useState("");
  const root = useRef<HTMLDivElement>(null);
  const all = db.branches;
  const looked = term.trim().toLowerCase();
  const rows: readonly Kin[] = useMemo(() => {
    const tree = kin(all, draft?.from.id);
    return looked ? tree.flatMap((k) => (!k.branch || calledBranch(k.branch, all).toLowerCase().includes(looked) ? [{ branch: k.branch, follows: [], parent: false }] : [])) : tree;
  }, [all, draft, looked]);
  const largest = Math.max(1, ...all.map((b) => b.storage_bytes ?? 0));
  const spent = bill && bill !== none && bill.metered ? bill.branches : null;
  const gone = spent?.reduce((n, b) => n + (b.name === null ? b.total_usd : 0), 0) ?? 0;

  useLayoutEffect(() => {
    if (draft) root.current!.querySelector(".pgb-naming")?.scrollIntoView({ block: "nearest" });
  }, [draft]);
  useLayoutEffect(() => {
    if (fresh) root.current!.querySelector<HTMLButtonElement>(`[data-branch="${CSS.escape(fresh)}"] .rp-copy`)?.focus();
  }, [fresh]);

  function keys(e: KeyboardEvent<HTMLDivElement>) {
    const by = { ArrowDown: 1, ArrowUp: -1 }[e.key];
    const hits = [...e.currentTarget.querySelectorAll<HTMLButtonElement>(".pgb-hit")];
    const i = hits.indexOf(e.target as HTMLButtonElement);
    if (!by || i < 0) return;
    e.preventDefault();
    hits[i + by]?.focus();
  }
  return (
    <div className="pg-place pgb" ref={root}>
      <Bar>
        <strong className="pg-one">{all.length === 1 ? "1 branch" : `${all.length} branches`}</strong>
        <div className="pg-end">
          {all.length > FIND && (
            <label className="pg-search">
              <Search />
              <input aria-label="Find a branch" placeholder="Find" value={term} onChange={(e) => find(e.target.value)} />
            </label>
          )}
          {can.change ? (
            <button type="button" className="pg-new" title="New branch (B)" onClick={() => setDraft({ from: selected })}>
              <Plus />
              New branch
            </button>
          ) : (
            <span className="pg-only">
              Only admins make branches. <AskAdmins />
            </span>
          )}
        </div>
      </Bar>
      <div className="pgb-list" onKeyDown={keys}>
        <div className="pgb-head" aria-hidden>
          <span>Branch</span>
          <span>Size</span>
          <span>Now</span>
          {spent && <span>This month</span>}
        </div>
        {rows.map((k) =>
          k.branch ? (
            <Row key={k.branch.id} branch={k.branch} kin={k} largest={largest} usd={spent ? (spent.find((s) => s.branch_id === k.branch!.id)?.total_usd ?? 0) : undefined} users={runs?.[k.branch.id]} />
          ) : (
            <div key="naming" className="pgb-branch pgb-naming">
              <Rails {...k} />
              <Naming of={naming} className="pg-naming" inside="pgb-fields" style={{ paddingLeft: indent(k) }} />
            </div>
          ),
        )}
        {looked && !rows.some((k) => k.branch) && <p className="pg-none">No branch has that name</p>}
        {!looked && all.length === 1 && !draft && (
          <p className="pgb-first">
            A branch is a copy of {selected.name} to try something on: a new column, a migration, a preview of your app. It has all its rows from the first second, and {selected.name} stays as it is.
          </p>
        )}
        {gone > 0 && !looked && (
          <p className="pgb-gone">
            Branches that are deleted now
            <span className="pg-money">{cents(gone)}</span>
          </p>
        )}
      </div>
    </div>
  );
}

const STEP = 24;
const indent = ({ follows }: Kin) => follows.length * STEP;
/** The lines from what it came from, and on to what came from it. */
function Rails({ follows, parent }: Kin) {
  return (
    <div className="pgb-rails" aria-hidden>
      {follows.map((more, i) => (
        <i key={i} data-turn={i === follows.length - 1 || undefined} data-more={more || undefined} style={{ left: i * STEP }} />
      ))}
      {parent && <i data-starts="" style={{ left: follows.length * STEP }} />}
    </div>
  );
}

function Row({ branch: b, kin: k, largest, usd, users }: { branch: Branch; kin: Kin; largest: number; /** Left out where nothing is metered. */ usd?: number; /** Whose data it is: "web's preview". */ users?: readonly string[] }) {
  const { card, can, usedBy } = useOpenCard();
  const page = useDb();
  const { db, doing, fresh, setFresh } = page;
  const parent = parentOf(db, b);
  const selected = b.id === page.branch.id;
  const now = doing[b.id];
  const stuck = !now && notBack(db, b);
  const e = b.endpoint;
  const names = b.id === mainOf(db)?.id ? usedBy.map((u) => u.name) : users;
  const kept = keptFrom(b);
  // One that was made of an earlier moment says of which.
  const earlier = b.parent_at && b.created_at - b.parent_at > 120;
  const from = kept ? `Kept when ${kept.of} was brought back` : parent ? (earlier ? `From ${parent.name} as it was ${momentOf(b.parent_at!)}` : `From ${parent.name}, ${dateAt(b.created_at)}`) : b.parent_id ? `From a branch that's deleted, ${dateAt(b.created_at)}` : `Made ${dateAt(b.created_at)}`;
  const bytes = b.storage_bytes || null;
  return (
    <div className="pgb-branch" data-branch={b.id} data-selected={selected || undefined} style={{ "--in": `${indent(k)}px` } as CSSProperties}>
      <Rails {...k} />
      <div className="pgb-row">
        <button type="button" className="pgb-hit" aria-pressed={selected} aria-label={"Choose " + calledBranch(b, db.branches)} onClick={() => page.pick(b)} />
        <div className="pgb-name">
          <i data-state={now?.says ? "busy" : stuck || now?.failed ? "bad" : (e?.state ?? "suspended")} />
          <div>
            <span>
              <strong>
                <Named branch={b} />
              </strong>
              <LaneMenu branch={b} />
            </span>
            {fresh === b.id && can.contents ? (
              <CopyButton plain secret={() => uriOf(card.ref, b.id)} label="Copy connection string" enter onLeft={() => setFresh("")} />
            ) : (
              <small title={names?.length ? `${lists.format(names)} ${names.length === 1 ? "uses" : "use"} it` : undefined}>
                {from}
                {!!names?.length && `, used by ${names.length > 2 ? `${names[0]} and ${names.length - 1} others` : lists.format(names)}`}
              </small>
            )}
          </div>
        </div>
        <div className="pgb-size">
          {bytes && (
            <>
              <b>{formatBytes(bytes)}</b>
              <em aria-hidden>
                <i style={{ transform: `scaleX(${Math.max(0.012, bytes / largest)})` }} />
              </em>
            </>
          )}
        </div>
        <div className="pgb-now">
          {now?.says ? (
            <span role="status">
              <Still {...now} />
            </span>
          ) : (
            e && (
              <>
                <b data-bad={stuck || undefined}>{stuck ? "Didn't start" : e.state === "running" ? `Running, ${e.cu} CU` : e.state === "starting" ? "Waking" : "Asleep"}</b>
                <small>{e.state === "running" ? (e.connections === 1 ? "1 connection" : e.connections ? `${formatCount(e.connections)} connections` : "No connections") : e.last_active ? `Last used ${since(e.last_active)}` : ""}</small>
              </>
            )
          )}
        </div>
        {usd !== undefined && <span className="pg-money">{cents(usd)}</span>}
      </div>
      {now?.failed && (
        <p className="pgb-failed" role="alert">
          {now.failed}
          <Again of={now} className="pg-small" />
        </p>
      )}
      {selected && <Chosen branch={b} parent={parent} busy={!!now?.says} />}
    </div>
  );
}

/** "2.7 GB less than main" */
function against(mine: number, theirs: number, name: string) {
  const by = mine - theirs;
  return Math.abs(by) < theirs / 100 ? `As large as ${name}` : `${formatBytes(Math.abs(by))} ${by < 0 ? "less" : "more"} than ${name}`;
}

/** What to do with the one that's chosen, in sight. */
function Chosen({ branch: b, parent, busy }: { branch: Branch; parent?: Branch; busy: boolean }) {
  const { card, can } = useOpenCard();
  const page = useDb();
  const { go } = usePageAddress();
  const act = (Icon: typeof Moon, says: string, run: () => void, bad?: true): ReactNode => (
    <button type="button" className="rp-place" data-bad={bad} disabled={busy} onClick={run}>
      <Icon />
      {says}
    </button>
  );
  return (
    <div className="pgb-chosen">
      <div>
        {can.contents && <CopyButton className="rp-place" of={b.id} secret={() => uriOf(card.ref, b.id)} label="Copy connection string" />}
        {act(Table2, "Tables", () => go({ place: "tables" }))}
        {can.change && (
          <>
            {act(GitBranch, "New branch from here", () => page.setDraft({ from: b }))}
            {b.endpoint && (awake(b) ? act(Moon, "Put to sleep", () => void page.sleep(b)) : act(Power, "Wake", () => void page.wake(b)))}
            {parent && act(RotateCcw, `Reset to ${parent.name}`, () => void page.reset(b))}
            {b.parent_id && act(Trash2, "Delete", () => void page.remove(b), true)}
          </>
        )}
      </div>
      {parent && !!b.storage_bytes && !!parent.storage_bytes && <p>{against(b.storage_bytes, parent.storage_bytes, parent.name)}</p>}
      {/* Neither is woken for it. */}
      {parent && b.endpoint?.state === "running" && parent.endpoint?.state === "running" && <Differs branch={b} parent={parent} />}
    </div>
  );
}

const some = (all: readonly string[]) => (all.length > 6 ? `${all.slice(0, 5).join(", ")} and ${all.length - 5} more` : lists.format(all));
/** Tables and columns that only one of the two has. */
function Differs({ branch, parent }: { branch: Branch; parent: Branch }) {
  const [here, there] = [useTables(branch).value, useTables(parent).value];
  const found = useMemo(() => here && there && differs(here, there), [here, there]);
  if (!found) return null;
  const { only, lacks } = found;
  if (!only.length && !lacks.length) return <p>Same tables and columns as {parent.name}</p>;
  return (
    <>
      {only.length > 0 && (
        <p title={only.join("\n")}>
          Only on {branch.name}: <b>{some(only)}</b>
        </p>
      )}
      {lacks.length > 0 && (
        <p title={lacks.join("\n")}>
          Only on {parent.name}: <b>{some(lacks)}</b>
        </p>
      )}
    </>
  );
}
