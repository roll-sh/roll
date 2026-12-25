import { useMemo, useState, type FormEvent, type ReactNode } from "react";
import { Switch } from "@/components/agents/ui/switch";
import { esJson } from "@/lib/search-api";
import { snapshotName } from "@/lib/search-snapshots";
import { Folded, Pick } from "../settings";
import { Button } from "../states";
import { useIndexes, useSearch, why } from "./data";
import { gathered } from "./indexes";
import { called, patterns, reached, usual } from "./snapshots";
import type { Snaps } from "./snapshots-place";

export function Line({ name, children }: { name: ReactNode; children: ReactNode }) {
  return (
    <div className="se-set">
      <span>{name}</span>
      {children}
    </div>
  );
}

/** Where to, and which indexes: names, or patterns that also reach those made later. */
export function Which({ value, set, later }: { value: string; set: (text: string) => void; /** It's taken again and again. */ later?: boolean }) {
  const { cluster: c } = useSearch();
  const indexes = useIndexes(c).value;
  const own = useMemo(() => gathered(indexes ?? []).filter((h) => !h.system).map((h) => h.name).sort(), [indexes]);
  const list = patterns(value);
  const now = reached(list, own);
  return (
    <label>
      <span>
        Which indexes<small> empty means every one</small>
      </span>
      <input className="ls-text" value={value} placeholder="products, logs-*" spellCheck={false} autoCapitalize="none" autoComplete="off" onChange={(e) => set(e.target.value)} />
      {list.length > 0 && indexes && now.join() !== list.join() && <small>{now.length ? `${later ? "Now that's " : "That's "}${now.slice(0, 4).join(", ")}${now.length > 4 ? ` and ${now.length - 4} more` : ""}.` : later ? "None is called that now." : "None is called that."}</small>}
    </label>
  );
}
export function Into({ of, value, set }: { of: Snaps; value: string; set: (name: string) => void }) {
  return (
    <Line name="Kept in">
      <Pick label="Kept in" value={value} options={of.places.filter((p) => !p.reads || p.name === value).map((p) => [p.name, called(p) + (p.reads ? ", only read" : "")] as const)} onChange={set} />
    </Line>
  );
}

/** A copy taken now. */
export function NewCopy({ of, made }: { of: Snaps; made: (key: string) => void }) {
  const { cluster: c } = useSearch();
  const [into, put] = useState(() => usual(of.places));
  const [name, call] = useState(() => snapshotName(new Date()));
  const [which, take] = useState("");
  const [global, also] = useState(true);
  const [partial, skip] = useState(false);
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    const called = name.trim();
    if (busy) return;
    if (!called) return say("Give it a name.");
    work(true);
    say("");
    const list = patterns(which);
    try {
      await esJson(c.id, "PUT", `/_snapshot/${encodeURIComponent(into)}/${encodeURIComponent(called)}`, { ...(list.length && { indices: list.join(",") }), include_global_state: global, ...(partial && { partial }) });
      await of.again();
      made(`${into}/${called}`);
    } catch (e) {
      say(why(e));
      work(false);
    }
  };
  return (
    <div className="se-feed">
      <div>
        <h2>Take a snapshot</h2>
        <form className="se-apps se-model" onSubmit={submit} onInput={() => say("")}>
          <Into of={of} value={into} set={put} />
          <Which value={which} set={take} />
          <Folded title="More">
            <label>
              Its name
              <input className="ls-text" value={name} spellCheck={false} autoCapitalize="none" autoComplete="off" onChange={(e) => call(e.target.value.toLowerCase().replace(/\s+/g, "-"))} />
            </label>
            <label className="se-switch">
              <span>Templates, pipelines and settings too</span>
              <Switch size="sm" checked={global} onCheckedChange={also} />
            </label>
            <label className="se-switch">
              <span>
                Even if part of an index can&apos;t be read
                <small>Otherwise no snapshot is taken then</small>
              </span>
              <Switch size="sm" checked={partial} onCheckedChange={skip} />
            </label>
          </Folded>
          <p>It&apos;s taken while the cluster works on. Only what changed since the last snapshot in the same place is added.</p>
          {wrong && <p role="alert">{wrong}</p>}
          <div>
            <Button type="submit" data-main disabled={busy}>
              {busy ? "Starting" : "Take it now"}
            </Button>
          </div>
        </form>
      </div>
    </div>
  );
}
