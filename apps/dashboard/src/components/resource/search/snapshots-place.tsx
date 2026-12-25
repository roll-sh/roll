import { useCallback, useEffect, useMemo, useState } from "react";
import { ChevronRight, Pause, Plus } from "lucide-react";
import { formatBytes } from "@/lib/roll-api";
import { esJson } from "@/lib/search-api";
import { slmRows, smRows, type Repository, type SlmPolicyInfo, type SmDoc, type SmExplain, type SnapshotInfo } from "@/lib/search-snapshots";
import { usePageAddress } from "../address";
import { Pick } from "../settings";
import { Button, Lost, Say } from "../states";
import { copied } from "./copied";
import { moment, useSearch, why } from "./data";
import { NewBucket, OneBucket } from "./snapshot-bucket";
import { NewCopy } from "./snapshot-new";
import { OneCopy } from "./snapshot-one";
import { NewPlan, OnePlan } from "./snapshot-plan";
import { called, copiesOf, keepSays, keyOf, placeOf, planStands, running, saysOf, slmPlan, smPlan, whenSays, whereIs, type Copy, type Place, type Plan } from "./snapshots";
import "../nosql/tables.css";
import "./ask.css";
import "./models.css";
import "./tools.css";
import "./pipelines.css";
import "./connectors.css";
import "./snapshots.css";

const enc = encodeURIComponent;
type Held = Copy[] | { wrong: string };
export type Snaps = { places: Place[]; copies: Record<string, Held | undefined>; plans: Plan[]; /** Nothing is taken by itself: somebody stopped it for the whole cluster. */ stopped: boolean; again: () => Promise<void> };
export const heldIn = (s: Snaps, place: string) => (Array.isArray(s.copies[place]) ? (s.copies[place] as Copy[]) : []);
const LOOKS_AGAIN = 2500;

/** Copies of indexes: where they're kept, what takes them by itself, and each of them. */
export default function Snapshots() {
  const { cluster: c } = useSearch();
  const { asked, go } = usePageAddress();
  const [places, put] = useState<Place[]>();
  const [copies, hold] = useState<Record<string, Held | undefined>>({});
  const [plans, plan] = useState<{ all: Plan[]; stopped: boolean }>();
  const [wrong, say] = useState("");
  const [term, find] = useState("");
  const [only, choose] = useState("");
  const os = c.flavor === "opensearch";

  const readPlans = useCallback(async () => {
    if (os) {
      // It has no word on them until there's a first one.
      const [list, says] = await Promise.all([esJson<{ policies: SmDoc[] }>(c.id, "GET", "/_plugins/_sm/policies"), esJson<{ policies: SmExplain[] }>(c.id, "GET", "/_plugins/_sm/policies/*/_explain").catch(() => null)]);
      return plan({ all: smRows(list, says).map(smPlan), stopped: false });
    }
    const [list, is] = await Promise.all([esJson<Record<string, SlmPolicyInfo>>(c.id, "GET", "/_slm/policy"), esJson<{ operation_mode: string }>(c.id, "GET", "/_slm/status").catch(() => null)]);
    plan({ all: slmRows(list).map(slmPlan), stopped: !!is && is.operation_mode !== "RUNNING" });
  }, [c.id, os]);
  // Each bucket is read by itself: one far away doesn't keep the others waiting.
  const readCopies = useCallback(
    (of: readonly string[]) =>
      Promise.all(
        of.map(async (name) => {
          const held = await esJson<{ snapshots: SnapshotInfo[] }>(c.id, "GET", `/_snapshot/${enc(name)}/_all${os ? "" : "?index_details=true"}`).then(
            (r): Held => copiesOf(name, r.snapshots),
            (e): Held => ({ wrong: why(e) }),
          );
          hold((all) => ({ ...all, [name]: held }));
        }),
      ),
    [c.id, os],
  );
  const read = useCallback(async () => {
    const all = Object.entries(await esJson<Record<string, Repository>>(c.id, "GET", "/_snapshot")).map(([n, r]) => placeOf(n, r));
    all.sort((a, b) => Number(b.roll) - Number(a.roll) || a.name.localeCompare(b.name));
    put(all);
    await Promise.all([readPlans(), readCopies(all.map((p) => p.name))]);
  }, [c.id, readPlans, readCopies]);
  const again = useCallback(() => {
    say("");
    read().catch((e) => say(why(e)));
  }, [read]);
  useEffect(again, [again]);

  const rows = useMemo(
    () =>
      // Of the buckets that are here: one somebody stopped using was read before.
      (places ?? [])
        .flatMap((p) => (Array.isArray(copies[p.name]) ? (copies[p.name] as Copy[]) : []))
        .sort((a, b) => (b.startMs ?? 0) - (a.startMs ?? 0)),
    [copies, places],
  );
  // While one is taken, only where it goes is read again.
  const live = [...new Set([...rows.filter(running).map((s) => s.repository), ...(plans?.all ?? []).filter((p) => p.busy).map((p) => p.into)])].sort().join("\n");
  useEffect(() => {
    if (!live) return;
    const t = setInterval(() => document.hidden || void Promise.all([readPlans(), readCopies(live.split("\n"))]).catch(() => {}), LOOKS_AGAIN);
    return () => clearInterval(t);
  }, [live, readPlans, readCopies]);

  if (!places || !plans) return wrong ? <Say title="Couldn't read the snapshots" action={<Button onClick={again}>Try again</Button>}>{wrong}</Say> : null;
  const all: Snaps = { places, copies, plans: plans.all, stopped: plans.stopped, again: read };
  const writable = places.filter((p) => !p.reads);
  const back = { snapshot: null, bucket: null, schedule: null, make: null };

  if (asked.make === "copy" && writable.length) return <NewCopy of={all} made={(snapshot) => go({ ...back, snapshot }, true)} />;
  if (asked.make === "schedule" && writable.length) return <NewPlan of={all} made={(schedule) => go({ ...back, schedule }, true)} />;
  if (asked.make) return <NewBucket kind={asked.make} choose={(make) => go({ make })} of={all} made={(bucket) => go({ ...back, bucket }, true)} />;
  const copy = asked.snapshot && rows.find((s) => keyOf(s) === asked.snapshot);
  if (copy) return <OneCopy key={asked.snapshot} copy={copy} of={all} gone={() => go({ snapshot: null }, true)} />;
  const inside = asked.snapshot && places.find((p) => asked.snapshot!.startsWith(p.name + "/"));
  if (inside && copies[inside.name] === undefined) return null;
  const place = asked.bucket && places.find((p) => p.name === asked.bucket);
  if (place) return <OneBucket key={place.name} place={place} of={all} gone={() => go({ bucket: null }, true)} />;
  const one = asked.schedule && plans.all.find((p) => p.id === asked.schedule);
  if (one) return <OnePlan key={one.id} plan={one} of={all} gone={() => go({ schedule: null }, true)} />;
  const lost = asked.snapshot ? `There's no snapshot called ${asked.snapshot.split("/").slice(1).join("/")} here.` : asked.bucket ? `There's no bucket called ${asked.bucket} here.` : asked.schedule ? `There's no schedule called ${asked.schedule} here.` : "";
  const shown = only ? rows.filter((s) => s.repository === only) : rows;
  return (
    <>
      {lost && <Lost clear={() => go(back, true)}>{lost}</Lost>}
      <div className="se-models se-snaps">
        <div>
          <header>
            <p>{writable.some((p) => !p.roll) || !plans.all.some((p) => p.id === "cloud-snapshot-policy") ? "A snapshot holds indexes as they were when it was taken. Any of them can be brought back." : "roll takes a snapshot every day and keeps them with the cluster, so they go when it's deleted. Snapshots in a bucket of your own stay."}</p>
            <Button data-main={writable.some((p) => !p.roll) || undefined} disabled={!writable.length} title={writable.length ? undefined : "Add a bucket first"} onClick={() => go({ make: "copy" })}>
              Take a snapshot
            </Button>
          </header>
          <section>
            <header>
              <h2>Kept in</h2>
              <button className="rp-place" onClick={() => go({ make: "bucket" })}>
                <Plus />
                Add a bucket
              </button>
            </header>
            <ul>
              {places.map((p) => {
                const held = copies[p.name];
                return (
                  <li key={p.name}>
                    <button onClick={() => go({ bucket: p.name })}>
                      <span>
                        <strong title={p.name}>{called(p)}</strong>
                        <small title={whereIs(p)}>{whereIs(p)}</small>
                      </span>
                      <span>{Array.isArray(held) ? countOf(held.length) : held ? "" : "Reading it"}</span>
                      <span data-bad={held && "wrong" in held ? true : undefined}>{held && "wrong" in held ? "Can't be read" : p.reads ? "Only read" : ""}</span>
                      <ChevronRight />
                    </button>
                  </li>
                );
              })}
            </ul>
            {!places.length && <p>No place yet. Add a bucket to keep snapshots in.</p>}
          </section>
          <section>
            <header>
              <h2>Schedules</h2>
              <button className="rp-place" disabled={!writable.length} title={writable.length ? undefined : "Add a bucket first"} onClick={() => go({ make: "schedule" })}>
                <Plus />
                New schedule
              </button>
            </header>
            {plans.stopped && <Stopped again={readPlans} />}
            {plans.all.length ? (
              <ul>
                {plans.all.map((p) => {
                  const into = places.find((x) => x.name === p.into);
                  const is = planStands(p, into, plans.stopped);
                  const off = !is.bad && !is.busy && (p.off || plans.stopped);
                  return (
                    <li key={p.id}>
                      <button onClick={() => go({ schedule: p.id })}>
                        <span>
                          <strong title={p.id}>{p.id}</strong>
                          <small>{whenSays(p.when, p.zone)}</small>
                        </span>
                        <span>{`${called(into, p.into)}. ${keepSays(p.keeps)}`}</span>
                        <span data-bad={is.bad} data-busy={is.busy} data-off={off || undefined}>
                          {off && <Pause />}
                          {is.says}
                        </span>
                        <ChevronRight />
                      </button>
                    </li>
                  );
                })}
              </ul>
            ) : (
              <p>None yet.</p>
            )}
          </section>
          <section>
            <header>
              <h2>Snapshots</h2>
              {places.length > 1 && <Pick plain label="Kept in" value={only} options={[["", "All of them"], ...places.map((p) => [p.name, called(p)] as const)]} onChange={choose} />}
            </header>
            <CopyList copies={shown} places={places} term={term} find={find} none={rows.length ? "None there yet." : places.some((p) => !copies[p.name]) ? "Reading them." : "None yet."} />
          </section>
        </div>
      </div>
    </>
  );
}

export const countOf = (n: number) => `${n} ${n === 1 ? "snapshot" : "snapshots"}`;
const FIRST = 14;

/** Copies, newest first, a page of them at a time. */
export function CopyList({ copies, places, term, find, none }: { copies: readonly Copy[]; /** Said of each, where they're of several. */ places?: readonly Place[]; term: string; find: (term: string) => void; none: string }) {
  const { go } = usePageAddress();
  const [most, show] = useState(FIRST);
  const has = term.trim().toLowerCase();
  const found = has ? copies.filter((s) => s.name.toLowerCase().includes(has) || copied(s.indices).some((i) => i.toLowerCase().includes(has))) : copies;
  if (!copies.length) return <p>{none}</p>;
  return (
    <>
      {copies.length > FIRST && <input className="ls-text" data-words="" aria-label="Find a snapshot" placeholder="Find a snapshot by its name or an index in it" value={term} onChange={(e) => (find(e.target.value), show(FIRST))} />}
      {found.length ? (
        <ul>
          {found.slice(0, most).map((s) => {
            const held = copied(s.indices).length;
            const is = saysOf(s);
            return (
              <li key={keyOf(s)}>
                <button onClick={() => go({ snapshot: keyOf(s), bucket: null, schedule: null })}>
                  <span>
                    <strong>{s.startMs ? moment(s.startMs / 1000) : s.name}</strong>
                    <small title={s.name}>{s.name}</small>
                  </span>
                  <span title={copied(s.indices).join(", ")}>{`${held} ${held === 1 ? "index" : "indexes"}${s.sizeBytes ? `, ${formatBytes(s.sizeBytes)}` : ""}`}</span>
                  <span data-bad={is.bad} data-busy={is.busy}>
                    {is.says || (places && called(places.find((p) => p.name === s.repository), s.repository))}
                  </span>
                  <ChevronRight />
                </button>
              </li>
            );
          })}
        </ul>
      ) : (
        <p>No snapshot has that in it.</p>
      )}
      {found.length > most && (
        <button className="ns-follow" onClick={() => show(most + 50)}>
          {`Show ${Math.min(50, found.length - most)} more`}
        </button>
      )}
    </>
  );
}

/** Elasticsearch can stop every schedule at once. */
function Stopped({ again }: { again: () => Promise<void> }) {
  const { cluster: c } = useSearch();
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  return (
    <div className="se-stopped">
      <p role={wrong ? "alert" : undefined}>{wrong || "Somebody stopped them all, so nothing is taken by itself and nothing old is deleted."}</p>
      <Button
        disabled={busy}
        onClick={() => {
          work(true);
          esJson(c.id, "POST", "/_slm/start")
            .then(again)
            .catch((e) => say(why(e)))
            .finally(() => work(false));
        }}
      >
        Start them again
      </Button>
    </div>
  );
}
