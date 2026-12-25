import { useEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { ArrowDown, ArrowLeft, Ellipsis, Globe, KeyRound, Lock, Plus } from "lucide-react";
import { useNavigate, useSearch } from "@tanstack/react-router";
import { useReducedMotion } from "@roll/brand";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/agents/ui/menu";
import { Link } from "@/components/link";
import { formatCount } from "@/lib/format-count";
import { formatBytes } from "@/lib/roll-api";
import { useRunsRoll } from "@/lib/runs-roll";
import { agoMs, type AccessKey, type CreatedKey } from "@/lib/storage-api";
import { AppShell } from "../../app-shell";
import { as, Chart, type Follow, type Reading } from "../../resource/chart";
import { Acting } from "../../resource/bucket/acting";
import { seriesOf, spans, type Span } from "../../resource/bucket/data";
import { DamagedBeside } from "../../resource/bucket/damaged";
import { Face } from "../../resource/face";
import type { Series } from "../../resource/numbers";
import { money, Spend } from "../../resource/spend";
import { AdminsOnly } from "../../ui";
import { ACCOUNTS_HREF, API_HREF, IAM_HREF, ROLES_HREF } from "../console";
import { Checked, Damage, Prices } from "./check";
import { billOf, goneOf, monthDays, rowsOf, strayOf, useBuckets, useInfo, useKeys, useUsage, wideOf, type Row } from "./data";
import { envOf, KeyBeside, may, NewKeyBeside, useBucketHref } from "./key";
import "../../resource/resource.css";
import "../../resource/postgres/postgres.css";
import "../../resource/bucket/bucket.css";
import "./all.css";

const short = (n: number) => formatCount(n).replace(/\.0+(?=[kMB])/, "");
const count = { ...as.count, read: (v: number) => [short(v)] as const };
const readings: readonly (Reading & { key: NonNullable<Asks["metric"]> | "stored" })[] = [
  // What's there now, not what a day came to.
  { key: "stored", name: "Stored", whole: true, ...as.bytes },
  { key: "usd", name: "Spend a day", read: (v) => [money(v)] },
  { key: "reads", name: "Reads", ...count },
  { key: "writes", name: "Writes", ...count },
  { key: "out", name: "Traffic out", also: { key: "cached", name: "from the cache" }, ...as.bytes },
];
/** What the address says; what it opens with isn't in it. */
export type Asks = { range?: "7d" | "90d"; metric?: "usd" | "reads" | "writes" | "out"; by?: "grew" | "usd"; /** Only those with files anyone can open. */ open?: 1; /** The key that's looked at, or `new`. */ key?: string; /** The bucket whose damaged files are listed. */ damaged?: string };
type Order = NonNullable<Asks["by"]> | "stored";
const orders: Record<Order, string> = { stored: "Stored", grew: "Growth", usd: "This month" };
/** Every bucket of this roll at once, for whoever runs it: how much, what it costs, which one grows, who can open them. */
export function AllStorage() {
  const asks = useSearch({ strict: false }) as Asks;
  const navigate = useNavigate();
  // Back closes a key, which has a phone's whole page.
  const go = (change: Asks) => void navigate({ to: ".", search: { ...asks, ...change } as never, replace: !(change.key || change.damaged) || !!(asks.key || asks.damaged), resetScroll: false });
  const { range: span = "30d", metric, by = "stored" } = asks;
  const runs = useRunsRoll();
  const buckets = useBuckets(!!runs);
  const used = useUsage(spans[span], !!runs);
  const month = useUsage(monthDays(), !!runs);
  const keys = useKeys(!!runs);
  const info = useInfo(!!runs);
  const key = keys.value?.find((k) => k.id === asks.key);
  // Their secrets are nowhere else: gone with the page.
  const [made, keep] = useState<Readonly<Record<string, CreatedKey>>>({});
  const follow: Follow = useRef(() => {});
  const days = useMemo(() => ({ ...used, value: used.value && nowOf(seriesOf(used.value.daily, span)) }), [used, span]);
  const rows = useMemo(() => buckets.value && rowsOf(buckets.value, span, used.value, month.value), [buckets.value, span, used.value, month.value]);
  const born = Math.floor(Math.min(...(buckets.value ?? []).map((b) => b.created_at)) / 1000);
  const refused = runs === false || buckets.error && "status" in buckets.error && buckets.error.status === 403;
  return (
    <AppShell bleed ownHeader crumb="All of storage">
      <div className="rp-page sa" style={{ "--kind": "var(--kind-bucket)" } as CSSProperties}>
        <Top count={rows?.length} />
        <Acting />
        <div className="rp-room">
          <div className="rp-body">
            {refused ? (
              <div className="sa-refused">
                <AdminsOnly what="this page" />
              </div>
            ) : (
              <div className="bu">
                <div className="bu-top">
                  <Open rows={rows} only={!!asks.open} pick={(on) => go({ open: on ? 1 : undefined })} />
                  <div className="rc-ranges" role="group" aria-label="Range">
                    {(Object.keys(spans) as Span[]).map((s) => (
                      <button key={s} aria-pressed={s === span} onClick={() => go({ range: s === "30d" ? undefined : s })}>
                        {s}
                      </button>
                    ))}
                  </div>
                </div>
                {info.value && buckets.value && <Damage info={info.value} buckets={buckets.value} show={(name) => go({ damaged: name, key: undefined })} />}
                {used.error && !used.value ? <Late what="its numbers" again={used.again} /> : <Chart of={days} readings={readings} metric={metric} pick={(m) => go({ metric: m as Asks["metric"] })} since={Number.isFinite(born) ? born : undefined} follow={follow} />}
                <div className="bu-both">
                  <div className="sa-lists">
                    {rows ? <Buckets rows={rows} by={by} only={!!asks.open} all={() => go({ open: undefined })} sort={(o) => go({ by: o === "stored" ? undefined : o })} gone={goneOf(buckets.value!, month.value)} /> : buckets.error ? <Late what="the buckets" again={buckets.again} /> : null}
                    <Keys keys={keys} ready={!!rows && !!keys.value} stray={strayOf(keys.value ?? [], buckets.value ?? []).filter(() => !!buckets.value)} at={asks.key} look={(id) => go({ key: id, damaged: undefined })} />
                    {info.value && buckets.value && <Checked info={info.value} buckets={buckets.value} />}
                  </div>
                  <div className="sa-spend">
                    <Spend bill={month.value && billOf(month.value)} late={month.error ? month.again : undefined} parts={{ stored: "Stored", out: "Traffic out", reads: "Reads", writes: "Writes" }} follow={follow} />
                    {info.value && <Prices of={info.value.pricing} />}
                  </div>
                </div>
              </div>
            )}
          </div>
          {runs && asks.damaged && <DamagedBeside bucket={asks.damaged} close={() => go({ damaged: undefined })} />}
          {asks.key === "new" && buckets.value && (
            <NewKeyBeside
              buckets={buckets.value}
              close={() => go({ key: undefined })}
              made={(k) => {
                keep((all) => ({ ...all, [k.id]: k }));
                go({ key: k.id });
              }}
            />
          )}
          {key && <KeyBeside key={key.id} of={key} env={made[key.id] && envOf(made[key.id], buckets.value?.[0])} close={() => go({ key: undefined })} />}
        </div>
      </div>
    </AppShell>
  );
}

const nowOf = (s: Series): Series => ({ ...s, totals: { ...s.totals, stored: s.series.stored!.findLast((n) => n !== null) ?? null } });

const elsewhere = [
  ["Roles", ROLES_HREF],
  ["Users and policies", IAM_HREF],
  ["Accounts", ACCOUNTS_HREF],
  ["Developer API", API_HREF],
] as const;
function Top({ count }: { count?: number }) {
  const navigate = useNavigate();
  return (
    <div className="rp-head" data-titlebar>
      <i className="rp-rule" />
      <button className="rp-back" onClick={() => (window.history.length > 1 ? window.history.back() : void navigate({ href: "/dashboard" }))} aria-label="Back">
        <ArrowLeft />
      </button>
      <div className="rp-title">
        <Face kind="bucket" />
        <div>
          <strong>All of storage</strong>
          <p>{count === undefined ? "\u00a0" : `${count} ${count === 1 ? "bucket" : "buckets"}`}</p>
        </div>
      </div>
      <nav />
      <Menu>
        <MenuTrigger className="rp-place rp-more" aria-label="More">
          <Ellipsis />
        </MenuTrigger>
        <MenuPopup align="end">
          {elsewhere.map(([name, href]) => (
            <MenuItem key={href} onClick={() => void navigate({ href })}>
              {name}
            </MenuItem>
          ))}
        </MenuPopup>
      </Menu>
    </div>
  );
}

function Late({ what, again }: { what: string; again: () => Promise<void> }) {
  return (
    <p className="sa-late" role="status">
      Couldn&apos;t read {what}.{" "}
      <button type="button" onClick={() => void again()}>
        Try again
      </button>
    </p>
  );
}

const isOpen = (r: Row) => r.is !== "private";
function Open({ rows, only, pick }: { rows?: Row[]; only: boolean; pick: (on: boolean) => void }) {
  const open = rows?.filter(isOpen).length;
  if (!open)
    return (
      <p className="bu-open">
        {rows && <Lock />}
        <span>{rows && "Only people and apps with access can open any of it"}</span>
      </p>
    );
  return (
    <button type="button" className="bu-open sa-open" aria-pressed={only} onClick={() => pick(!only)}>
      <Globe />
      <span>{`${open} of ${rows!.length} buckets ${open === 1 ? "has" : "have"} files anyone with a link can open`}</span>
    </button>
  );
}

const size = (r: Row) => ({ stored: r.stored, grew: r.grew, usd: r.usd ?? 0 });
const tone = (i: number) => ["var(--kind)", ...[74, 56, 42, 31, 22].map((n) => `color-mix(in oklab, var(--kind) ${n}%, var(--raised))`)][Math.min(i, 5)];
function Buckets({ rows, by, only, all: every, sort, gone }: { rows: Row[]; by: Order; only: boolean; all: () => void; sort: (o: Order) => void; gone: { count: number; usd: number } }) {
  const page = useBucketHref();
  // Each keeps its colour however they're sorted.
  const large = [...rows].sort((a, b) => b.stored - a.stored);
  const tones = new Map(large.map((r, i) => [r.name, tone(i)]));
  const all = large.reduce((n, r) => n + r.stored, 0) || 1;
  const sorted = rows.filter((r) => !only || isOpen(r)).sort((a, b) => size(b)[by] - size(a)[by] || a.name.localeCompare(b.name));
  const root = useRef<HTMLElement>(null);
  const still = useReducedMotion();
  // What was asked for is further down, on a phone out of sight.
  useEffect(() => {
    if (only) root.current?.scrollIntoView?.({ block: "nearest", behavior: still ? "auto" : "smooth" });
  }, [only, still]);
  return (
    <section ref={root} className="bu-holds sa-buckets" data-by={by}>
      <header>
        <h2>{only ? "Buckets with files anyone can open" : "Buckets"}</h2>
        {only && (
          <button type="button" onClick={every}>
            Show all
          </button>
        )}
      </header>
      <div className="bu-bar" aria-hidden>
        {large.map((r) => (
          <i key={r.name} data-off={(only && !isOpen(r)) || undefined} style={{ flexGrow: r.stored / all, "--tone": tones.get(r.name) } as CSSProperties} />
        ))}
      </div>
      <div className="sa-row sa-names">
        {(Object.keys(orders) as Order[]).map((o) => (
          <button key={o} type="button" data-col={o} aria-pressed={o === by} title={o === "usd" ? "This month so far" : undefined} onClick={() => sort(o)}>
            {o === by && <ArrowDown />}
            {orders[o]}
          </button>
        ))}
      </div>
      <ul>
        {sorted.map((r) => {
          const { home, href } = page(r.name);
          const Mark = r.is === "private" ? Lock : Globe;
          return (
            <li key={r.name} style={{ "--tone": tones.get(r.name) } as CSSProperties}>
              <Link className="sa-row" href={href}>
                <i />
                <div>
                  <strong>{r.name}</strong>
                  <Mark aria-label={{ public: "Public", partly: "Partly public", private: "Private" }[r.is]} />
                  {r.damaged > 0 && <span data-bad>{r.damaged.toLocaleString("en-US")} damaged</span>}
                  <span>{[home?.name, r.branches && `${r.branches} ${r.branches === 1 ? "branch" : "branches"}`].filter(Boolean).join(", ")}</span>
                </div>
                <Line of={r.line} />
                <b data-col="stored">{formatBytes(r.stored)}</b>
                <span data-col="grew">{grew(r.grew)}</span>
                <span data-col="usd">{r.usd === undefined ? "" : money(r.usd)}</span>
              </Link>
            </li>
          );
        })}
      </ul>
      {gone.count > 0 && !only && (
        <p className="sa-gone">
          {gone.count === 1 ? "A bucket that was" : `${gone.count} buckets that were`} deleted this month cost {money(gone.usd)} so far
        </p>
      )}
    </section>
  );
}
const grew = (n: number) => (Math.abs(n) < 1024 ? "Same" : (n > 0 ? "+" : "−") + formatBytes(Math.abs(n)));

/** What it stored, from nothing at the bottom, so a bucket that only holds what it has is a flat line. */
function Line({ of }: { of: (number | null)[] }) {
  const top = Math.max(1, ...of.map((n) => n ?? 0));
  const at = of.flatMap((n, i) => (n === null ? [] : [`${((i / Math.max(1, of.length - 1)) * 84).toFixed(1)} ${(21 - (n / top) * 19).toFixed(1)}`]));
  return (
    <svg viewBox="0 0 84 22" className="sa-line" aria-hidden>
      {at.length > 1 && <path d={"M" + at.join("L")} />}
    </svg>
  );
}

/** Keys for one bucket are in its settings. These open several, so a lost one matters more. */
function Keys({ keys, stray, ready, at, look }: { keys: ReturnType<typeof useKeys>; stray: AccessKey[]; /** What's above them is there. */ ready: boolean; at?: string; look: (id: string) => void }) {
  const wide = wideOf(keys.value ?? []);
  const root = useRef<HTMLElement>(null);
  // A link to them (`#keys`) lands here once what's above them has its height.
  useEffect(() => {
    if (ready && window.location.hash === "#keys") root.current?.scrollIntoView?.({ block: "start" });
  }, [ready]);
  let says: ReactNode = null;
  if (keys.error && !keys.value) says = <Late what="the keys" again={keys.again} />;
  else if (keys.value && !wide.length) says = <p className="sa-gone">Every key is for one bucket. It&apos;s in that bucket&apos;s settings.</p>;
  return (
    <section ref={root} id="keys" className="bu-holds sa-keys">
      <header>
        <h2>Keys that open several buckets</h2>
        <button type="button" onClick={() => look("new")}>
          <Plus />
          New key
        </button>
      </header>
      {says}
      <List of={wide} at={at} look={look} />
      {stray.length > 0 && (
        <>
          <h3>For a bucket that isn&apos;t there</h3>
          <List of={stray} at={at} look={look} />
        </>
      )}
    </section>
  );
}
const List = ({ of, at, look }: { of: AccessKey[]; at?: string; look: (id: string) => void }) => (
  <ul>
    {of.map((k) => (
      <li key={k.id}>
        <button type="button" className="sa-row" aria-current={k.id === at || undefined} onClick={() => look(k.id)}>
          <KeyRound />
          <strong>{k.name}</strong>
          <span>{k.buckets ? k.buckets.join(", ") : "Every bucket"}</span>
          <span data-may>{may[k.permission]}</span>
          <span>{k.last_used_at ? `Used ${agoMs(k.last_used_at)}` : "Never used"}</span>
        </button>
      </li>
    ))}
  </ul>
);
