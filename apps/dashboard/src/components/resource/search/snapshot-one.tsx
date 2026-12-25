import { useEffect, useState } from "react";
import { RotateCcw, SquareTerminal, Trash2 } from "lucide-react";
import { Switch } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import { formatBytes } from "@/lib/roll-api";
import { esJson } from "@/lib/search-api";
import { recoveryProgress, type RecoveryProgress } from "@/lib/search-snapshots";
import { agoMs } from "@/lib/time";
import { usePageAddress } from "../address";
import { Folded } from "../settings";
import { Button } from "../states";
import { dateAt } from "../trace";
import { besideOf, bringing, copied, type Bringing } from "./copied";
import { intoView, moment, useIndexes, useSearch, why } from "./data";
import { asksToKeep, goesOf, staysSaid, type Goes } from "./goes";
import { gathered } from "./indexes";
import { called, running, saysOf, tookOf, type Copy } from "./snapshots";
import type { Snaps } from "./snapshots-place";

const enc = encodeURIComponent;
const MANY = 12;

/** One copy: what's in it, and bringing that back beside what's there. */
export function OneCopy({ copy: s, of, gone }: { copy: Copy; of: Snaps; gone: () => void }) {
  const { cluster: c, write } = useSearch();
  const { go } = usePageAddress();
  const indexes = useIndexes(c);
  const [picked, pick] = useState<ReadonlySet<string>>(new Set());
  const [term, find] = useState("");
  const [also, ask] = useState({ global: false, partial: false });
  const [busy, work] = useState("");
  const [wrong, say] = useState("");
  const [coming, bring] = useState<Bringing[]>([]);
  const [goes, know] = useState<Goes[]>([]);
  const place = of.places.find((p) => p.name === s.repository);
  const held = gathered(s.indices.map((index) => ({ index, size_bytes: s.sizes[index] ?? 0 }) as Parameters<typeof gathered>[0][number])).filter((h) => !h.system);
  const there = indexes.value?.map((i) => i.index);
  const here = copied(there ?? []);
  const at = (s.startMs ?? 0) / 1000;
  const path = `/_snapshot/${enc(s.repository)}/${enc(s.name)}`;
  const is = saysOf(s);
  const usable = s.state === "SUCCESS" || s.state === "PARTIAL";
  const chosen = held.filter((h) => !picked.size || picked.has(h.name)).map((h) => h.name);
  const has = term.trim().toLowerCase();
  const back = async () => {
    if (also.global && !(await confirmAction("Bring back its templates, pipelines and settings too? Those that are here under the same names are replaced by how they were in this snapshot.", { action: "Bring them back too", danger: true }))) return;
    work("back");
    say("");
    const taken = [...(there ?? []), ...coming.flatMap((b) => b.comes)];
    const those = await goesOf(c, besideOf(s.indices, chosen, taken));
    if (!(await asksToKeep(those))) return work("");
    know((was) => [...was, ...those.filter((g) => !was.some((w) => w.name === g.name))]);
    const left = bringing(s.indices, chosen, taken, dateAt(at), c.flavor === "opensearch");
    try {
      for (const [n, b] of left.entries()) {
        await esJson(c.id, "POST", `${path}/_restore`, { ...b.body, ...(also.global && !n && { include_global_state: true }), ...(also.partial && { partial: true }) });
        bring((all) => [...all, b]);
        // What isn't asked for yet stays chosen, should the next one be refused.
        pick(new Set(left.slice(n + 1).flatMap((b) => [...b.as.keys()])));
      }
    } catch (e) {
      const no = why(e);
      const part = /index \[([^\]]+)\] wasn't fully snapshotted/.exec(no)?.[1];
      say(part ? `${part} isn't whole in this snapshot. Choose the others, or allow it under What else comes back.` : no);
    }
    work("");
  };
  const remove = async () => {
    if (!(await confirmAction(`Delete this snapshot of ${at ? moment(at) : s.name}? What's in it can't be brought back afterwards. Other snapshots stay.`, { action: "Delete", danger: true }))) return;
    work("delete");
    say("");
    try {
      await esJson(c.id, "DELETE", path);
    } catch (e) {
      say(why(e));
      return work("");
    }
    gone();
    await of.again().catch(() => {});
  };
  return (
    <div className="se-feed">
      <div>
        <header>
          <div>
            <h2>{at ? moment(at) : s.name}</h2>
            <p data-bad={is.bad} data-busy={is.busy} role="status">
              {is.busy ? is.says : `${is.says ? `${is.says}. ` : ""}Taken ${agoMs(s.startMs ?? 0)}${s.durationMs === null ? "" : `, in ${tookOf(s.durationMs)}`}`}
            </p>
          </div>
        </header>
        {s.failures.slice(0, 5).map((f) => (
          <p key={f} role="alert">
            {f}
          </p>
        ))}
        {s.failures.length > 5 && <p>{`And ${s.failures.length - 5} more. Console has them all.`}</p>}
        <dl>
          <div>
            <dt>Name</dt>
            <dd>{s.name}</dd>
          </div>
          <div>
            <dt>Kept in</dt>
            <dd>
              <button className="ns-follow" onClick={() => go({ snapshot: null, bucket: s.repository })}>
                {called(place, s.repository)}
              </button>
            </dd>
          </div>
          {!!s.sizeBytes && (
            <div>
              <dt>Size</dt>
              <dd>{formatBytes(s.sizeBytes)}</dd>
            </div>
          )}
          {s.policy && (
            <div>
              <dt>Taken by</dt>
              <dd>
                {of.plans.some((p) => p.id === s.policy) ? (
                  <button className="ns-follow" onClick={() => go({ snapshot: null, schedule: s.policy })}>
                    {s.policy}
                  </button>
                ) : (
                  s.policy
                )}
              </dd>
            </div>
          )}
          {s.globalState && (
            <div>
              <dt>Also in it</dt>
              <dd>Templates, pipelines and settings</dd>
            </div>
          )}
        </dl>
        <section>
          <h3>{running(s) ? "What's going into it" : "What's in it"}</h3>
          {held.length > MANY && <input className="ls-text" data-words="" aria-label="Find an index" placeholder="Find an index" value={term} onChange={(e) => find(e.target.value)} />}
          <ul className="se-ticks" data-long={held.length > MANY || undefined}>
            {held
              .filter((h) => !has || h.name.toLowerCase().includes(has))
              .map((h) => (
                <li key={h.name}>
                  <label>
                    {usable && (
                      <input
                        type="checkbox"
                        checked={picked.has(h.name)}
                        onChange={() => {
                          const next = new Set(picked);
                          if (!next.delete(h.name)) next.add(h.name);
                          pick(next);
                        }}
                      />
                    )}
                    <span title={h.name}>{h.name}</span>
                    <small>{usable && here.includes(h.name) ? "Here too" : ""}</small>
                    <small>{h.bytes ? formatBytes(h.bytes) : ""}</small>
                  </label>
                </li>
              ))}
          </ul>
          {!held.length && <p>No index of your own.</p>}
        </section>
        {held.length > 0 && usable && (
          <>
            {chosen.some((n) => here.includes(n)) && <p>{`Nothing that's here is replaced. What's here already comes back beside it, with the day after its name.`}</p>}
            {(s.globalState || s.state === "PARTIAL") && (
              <Folded title="What else comes back">
                {s.globalState && (
                  <label className="se-switch">
                    <span>
                      Templates, pipelines and settings
                      <small>Replaces those of the same name that are here</small>
                    </span>
                    <Switch size="sm" checked={also.global} onCheckedChange={(global) => ask({ ...also, global })} />
                  </label>
                )}
                {s.state === "PARTIAL" && (
                  <label className="se-switch">
                    <span>
                      Indexes that aren&apos;t whole in it
                      <small>With what the snapshot has of them. Otherwise they&apos;re refused</small>
                    </span>
                    <Switch size="sm" checked={also.partial} onCheckedChange={(partial) => ask({ ...also, partial })} />
                  </label>
                )}
              </Folded>
            )}
            <div>
              <Button data-main={!coming.length || undefined} disabled={!!busy || !there} onClick={() => void back()}>
                <RotateCcw />
                {busy === "back" ? "Starting" : picked.size === 1 ? `Bring back ${chosen[0]}` : picked.size ? `Bring back ${picked.size} indexes` : held.length === 1 ? `Bring back ${held[0]!.name}` : "Bring everything back"}
              </Button>
            </div>
          </>
        )}
        {wrong && (
          <p role="alert" ref={intoView}>
            {wrong}
          </p>
        )}
        {coming.length > 0 && <Coming of={coming} goes={goes} again={async () => void (await indexes.again())} />}
        <footer>
          <Button onClick={() => write(`POST ${path}/_restore\n${JSON.stringify({ indices: chosen.join(","), rename_pattern: "(.+)", rename_replacement: "restored-$1", include_aliases: false }, null, 2)}`)}>
            <SquareTerminal />
            Open in Console
          </Button>
          {!place?.reads && (
            <Button disabled={!!busy || running(s)} title={running(s) ? "It's still being taken" : undefined} onClick={() => void remove()}>
              <Trash2 />
              Delete
            </Button>
          )}
        </footer>
      </div>
    </div>
  );
}

/** What's on its way back, until all of it is there. */
function Coming({ of, goes, again }: { of: readonly Bringing[]; goes: readonly Goes[]; again: () => Promise<void> }) {
  const { cluster: c } = useSearch();
  const { go } = usePageAddress();
  const [far, set] = useState<Map<string, RecoveryProgress>>(new Map());
  const [wrong, say] = useState("");
  const names = of.flatMap((b) => b.comes).join(",");
  const done = names.split(",").every((n) => far.get(n)?.done);
  const beside = of.reduce((n, b) => n + [...b.as].filter(([name, as]) => name !== as).length, 0);
  useEffect(() => {
    if (done) return void again().catch(() => {});
    let here = true;
    let reading = false;
    const look = async () => {
      if (reading || document.hidden) return;
      reading = true;
      try {
        const r = await esJson<Parameters<typeof recoveryProgress>[0]>(c.id, "GET", `/${names.split(",").map(enc).join(",")}/_recovery?ignore_unavailable=true`);
        if (here) set(new Map(recoveryProgress(r).map((p) => [p.index, p])));
        if (here) say("");
      } catch (e) {
        if (here) say(why(e));
      }
      reading = false;
    };
    void look();
    const t = setInterval(look, 1000);
    return () => {
      here = false;
      clearInterval(t);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `again` only reads the list once more
  }, [c.id, names, done]);
  return (
    <section className="se-coming" role="status" ref={intoView}>
      <h3>{done ? "It's back" : "On its way back"}</h3>
      <ul>
        {of.flatMap((b) =>
          [...b.as].map(([name, as]) => {
            const parts = b.comes.filter((n) => n === as || n.startsWith(`${as}-`) || (as === name && n.startsWith(`.ds-${name}-`)));
            const all = parts.map((n) => far.get(n));
            const is = all.length > 0 && all.every((p) => p?.done);
            const percent = all.reduce((sum, p) => sum + (p?.percent ?? 0), 0) / (all.length || 1);
            return (
              <li key={as}>
                <span title={as}>{as}</span>
                {is ? (
                  <button className="ns-follow" onClick={() => go({ place: "indexes", index: as === name || b.comes.includes(as) ? as : null })}>
                    Open it
                  </button>
                ) : (
                  <small>{all.some((p) => p?.percent) ? `${Math.floor(percent)}%` : "Waiting"}</small>
                )}
                <i data-done={is || undefined} style={{ "--part": `${is ? 100 : percent}%` } as React.CSSProperties} />
              </li>
            );
          }),
        )}
      </ul>
      {done && beside > 0 && <p>{staysSaid(c.flavor === "opensearch", beside > 1 || of.length > 1, goes)}</p>}
      {wrong && <p role="alert">{wrong}</p>}
    </section>
  );
}
