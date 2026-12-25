import { useRef, useState } from "react";
import { ArrowRight } from "lucide-react";
import { saving, setKnown, useKnown } from "@/lib/known";
import { formatCount } from "@/lib/format-count";
import { api, CU_STEPS, type Endpoint, type Health, type Project } from "@/lib/roll-api";
import { isViewerAdmin, useViewer } from "@/lib/viewer";
import { workspace } from "@/lib/workspace-store";
import { usePageAddress } from "../address";
import { sizeOf } from "../chart";
import { Still } from "../doing";
import { newest, none, useNumbers } from "../numbers";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { DeleteForGood, Line, Lines, Pick, Refused, Setting, SettingsPage, useKept, type Refusal } from "../settings";
import { SizeRange } from "../size-range";
import { money } from "../spend";
import { dateAt } from "../trace";
import { AppsThatCan, KeysThatCan, WhoCan } from "../who-can";
import { BranchMenu } from "./branch-menu";
import { CopyButton } from "../copy";
import { branchPath, pathOf, useDb } from "./data";
import { useKeep } from "./keep";
import { Password } from "./password";

type Limits = Of<Endpoint, "min_cu" | "max_cu" | "suspend_timeout_s">;
/** `Pick` is a menu here. */
type Of<T, K extends keyof T> = { [P in K]: T[P] };
const sleeps = [[60, "1 minute"], [300, "5 minutes"], [900, "15 minutes"], [3600, "1 hour"], [0, "Never"]] as const;
/** As the server counts a month (`quote`). */
const MONTH = 730;
/** The memory of 1 CU is how the server was started. One that doesn't say how much isn't guessed for. */
type Sized = Health & { mem_mb_per_cu?: number };
const lastHour = { range: "1h" } as const;
const between = (a: string, b: string) => (a === b ? a : `${a} to ${b}`);
/** "1 to 4 GB", "256 MB to 4 GB". */
function sizesBetween(a: number, b: number) {
  const [[least, small], [most, unit]] = [sizeOf(a), sizeOf(b)];
  return small === unit ? `${between(least, most)} ${unit}` : `${least} ${small} to ${most} ${unit}`;
}

export function Settings() {
  const kept = useKept();
  const { card, can, close, remove, usedBy } = useOpenCard();
  const { db, branch } = useDb();
  const { go } = usePageAddress();
  const { keep } = useKeep(kept);
  const n = db.branches.length;
  return (
    <SettingsPage
      kept={kept}
      sections={[
        { id: "compute", title: "Compute", children: <Compute kept={kept} /> },
        {
          id: "history",
          title: "History",
          children: (
            <Setting name="How far back you can go" hint="Any branch can be brought back to any second in it, or opened as it was then." control={keep}>
              {can.change && (
                <button className="ls-add" onClick={() => go({ place: "backups" })}>
                  <ArrowRight />
                  Go back in time
                </button>
              )}
            </Setting>
          ),
        },
        {
          id: "who",
          title: "Who can use it",
          children: (
            <>
              <WhoCan name="See rows, run SQL and get its password" others="its tables without their rows, its numbers, and how long its queries take" />
              <AppsThatCan />
              <KeysThatCan />
              {can.manage && can.contents && <Password key={branch.id} />}
            </>
          ),
        },
        { id: "about", title: "About", children: <About /> },
        ...(can.manage
          ? [
              {
                id: "delete",
                title: "Delete",
                last: true,
                children: (
                  <DeleteForGood
                    name={db.name}
                    what="database"
                    says={`${n === 1 ? "What's stored in it and its history" : `All ${n} branches, what's stored in them and their history`} go with it.${usedBy.length ? ` ${new Intl.ListFormat("en-US").format(usedBy.map((u) => u.name))} ${usedBy.length === 1 ? "connects" : "connect"} to it, and can't any more.` : ""}`}
                    done={async () => {
                      await api.deleteProject(card.ref);
                      close();
                      // Its card stands for nothing now. The canvas takes it off its own way where this person may.
                      if (remove) remove();
                      else workspace.forget("postgres", card.ref);
                    }}
                  />
                ),
              },
            ]
          : []),
      ]}
    />
  );
}

/** Each branch has a compute of its own. */
function Compute({ kept }: { kept: ReturnType<typeof useKept> }) {
  const { card, can } = useOpenCard();
  const { db, branch, again, restart, doing } = useDb();
  const { value: health } = useKnown<Sized>("/v1/health", { read: api.health });
  const [moving, move] = useState<readonly [number, number] | null>(null);
  const [refused, refuse] = useState<(Refusal & { branch: string }) | null>(null);
  /** On its way to the server, which hasn't said yet what size it has with it. */
  const [asking, ask] = useState(false);
  const looking = useRef("");
  looking.current = branch.id;
  const e = branch.endpoint;
  const now = doing[branch.id];
  const many = db.branches.length > 1;
  const { value: numbers } = useNumbers(can.change && e?.state === "running" ? branchPath(card.ref, branch.id) : null, lastHour);
  const memory = (numbers && numbers !== none && numbers.series.memory_bytes) || [];
  const used = numbers && numbers !== none ? memory[newest(numbers, memory)] : null;
  /** Of 1 CU, in bytes. */
  const each = (health?.mem_mb_per_cu ?? 0) * 1024 ** 2;
  /** More is in use now than it would have. */
  const tight = (cu: number) => !!e && e.state === "running" && cu < e.cu && !!each && !!used && used > cu * each;
  /** Its new limits are saved, and it's still larger. It comes down by itself, or when it next starts. */
  const waits = !asking && !moving && e?.state === "running" && e.cu > e.max_cu;

  const change = (to: Partial<Limits>, say: string, how: { undone?: (now: Endpoint) => string; refused?: (it: Refusal) => boolean } = {}) => {
    if (!e) return;
    let said = e;
    const was: Partial<Limits> = Object.fromEntries(Object.keys(to).map((k) => [k, e[k as keyof Limits]]));
    const show = (now: Partial<Limits>) => setKnown<Project>(pathOf(card.ref), (p) => ({ ...p, branches: p.branches.map((b) => (b.id === branch.id && b.endpoint ? { ...b, endpoint: { ...b.endpoint, ...now } } : b)) }));
    const send = (now: Partial<Limits>) => (ask(true), saving)(pathOf(card.ref), async () => void (said = await api.updateEndpoint(e.id, now))).finally(() => void again().finally(() => ask(false)));
    void kept.save(() => (show(to), send(to)), { say, undo: () => (show(was), send(was)), undone: how.undone && (() => how.undone!(said)), back: () => show(was), refused: how.refused });
  };
  const resize = (min_cu: number, max_cu: number) => {
    refuse(null);
    change({ min_cu, max_cu }, `Saved: ${between(String(min_cu), String(max_cu))} CU`, {
      // The limits come back at once. The size it had doesn't: it grows again when it needs to.
      undone: (now) => `Back to ${between(String(now.min_cu), String(now.max_cu))} CU.${now.state === "running" && now.cu < e!.cu ? ` It has ${now.cu} CU, and grows when it's busy` : ""}`.replace(/\.$/, ""),
      refused: (it) => looking.current === branch.id && (refuse({ ...it, branch: branch.id }), true),
    });
  };

  const which = many && <Setting name="Branch" hint="Each has a size of its own." control={<BranchMenu />} />;
  if (!e) return <>{which}<Setting hint={`${branch.name} has no compute.`} /></>;
  const [min, max] = moving ?? [e.min_cu, e.max_cu];
  const month = (cu: number) => cu * MONTH * (health?.pricing.usd_per_cu_hour ?? 0);
  const never = !e.suspend_timeout_s;
  const sizes = [...new Set([...CU_STEPS, e.min_cu, e.max_cu])].sort((a, b) => a - b);
  const rests = sleeps.some(([s]) => s === e.suspend_timeout_s) ? sleeps : [...sleeps, [e.suspend_timeout_s, `${e.suspend_timeout_s} seconds`] as const];
  const size = <b className="pg-size">{between(String(min), String(max))} CU</b>;
  return (
    <>
      {which}
      <Setting name="Size" hint={`${branch.name} grows and shrinks between these as it gets busy, without a restart.${e.state === "running" ? ` It has ${e.cu} CU and ${e.connections === 1 ? "1 connection" : `${formatCount(e.connections)} connections`} now.` : ""}`} control={size}>
        {can.change && (
          <SizeRange
            key={branch.id}
            unit="CU"
            sizes={sizes}
            min={e.min_cu}
            max={e.max_cu}
            onMove={move}
            onChange={resize}
          />
        )}
        <p className="ls-under">
          <span>
            {between(String(min), String(max))} vCPU{!!each && `, ${sizesBetween(min * each, max * each)} of memory`}
            {moving && tight(max) && `, and it's using ${sizeOf(used!).join(" ")} now`}
          </span>
          {health?.pricing && <span>{never ? between(money(month(min)), money(month(max))) : `At most ${money(month(max))}`} a month</span>}
        </p>
        {now?.says ? (
          <p className="ls-under" role="status"><Still {...now} /></p>
        ) : now?.failed ? (
          <Refused why={now.failed} again={now.again!} look={now.look} />
        ) : (
          waits && (
            <p className="ls-under" role="status">
              <span>
                Stays at {e.cu} CU until what it uses fits in {e.max_cu} CU, or until it next starts
                {can.change && (
                  <button className="pg-restart" onClick={() => void restart(branch)}>
                    Restart it now
                  </button>
                )}
              </span>
            </p>
          )
        )}
        {refused?.branch === branch.id && !moving && <Refused {...refused} again={() => (refuse(null), refused.again())} />}
      </Setting>
      <Setting
        name="Falls asleep after"
        hint={never ? "It's awake, and paid for, all the time." : "Without a connection. Asleep, only what it stores costs anything."}
        control={
          can.change ? (
            <Pick label="Falls asleep after" value={e.suspend_timeout_s} options={rests} onChange={(s) => change({ suspend_timeout_s: s }, s ? `${branch.name} falls asleep after ${rests.find(([v]) => v === s)![1]}` : `${branch.name} never sleeps`)} />
          ) : (
            <span className="pg-does">{rests.find(([v]) => v === e.suspend_timeout_s)![1]}</span>
          )
        }
      />
      {!can.change && (
        <Setting hint={<>Only admins can change these. <AskAdmins /></>} />
      )}
    </>
  );
}

/** $0.20, and $0.0425 where cents don't say it. */
const price = new Intl.NumberFormat("en-US", { style: "currency", currency: "USD", maximumFractionDigits: 4 }).format;
function About() {
  const { db, branch } = useDb();
  const { value: health } = useKnown<Health>("/v1/health", { read: api.health });
  const runsRoll = isViewerAdmin(useViewer());
  const id = (text: string) => <CopyButton className="ls-copy" text={text} label={text} />;
  return (
    <Setting>
      <Lines>
        <Line>
          <span>Postgres</span>
          <span className="ls-gap" />
          <b>{db.pg_version}</b>
        </Line>
        <Line>
          <span>Made</span>
          <span className="ls-gap" />
          <b>{dateAt(db.created_at)}</b>
        </Line>
        {health?.pricing && (
          <>
            <Line>
              <span>1 CU running for an hour</span>
              <span className="ls-gap" />
              <b>{price(health.pricing.usd_per_cu_hour)}</b>
            </Line>
            <Line>
              <span>1 GB stored for a month</span>
              <span className="ls-gap" />
              <b>{price(health.pricing.usd_per_gb_month)}</b>
            </Line>
          </>
        )}
        <Line>
          <span>Database</span>
          <span className="ls-gap" />
          {id(db.id)}
        </Line>
        <Line>
          <span>Branch {branch.name}</span>
          <span className="ls-gap" />
          {id(branch.id)}
        </Line>
        {branch.endpoint && (
          <Line>
            <span>Its compute</span>
            <span className="ls-gap" />
            {id(branch.endpoint.id)}
          </Line>
        )}
        {health && runsRoll && (
          <>
            <Line>
              <span>roll</span>
              <span className="ls-gap" />
              <b>{health.version}</b>
            </Line>
            <Line>
              <span>roll&apos;s proxy</span>
              <span className="ls-gap" />
              {id(health.proxy)}
            </Line>
            <Line>
              <span>roll&apos;s server</span>
              <span className="ls-gap" />
              <b>{formatCount(health.host_cpus)} vCPU</b>
            </Line>
          </>
        )}
      </Lines>
    </Setting>
  );
}
