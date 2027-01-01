import { useMemo, useState } from "react";
import { bytes, EXAMPLE_SHAPE as START, memory, type Server, type Shape, type Type } from "@/lib/tools/memory";
import { words } from "@/lib/tools/words/redis-memory";
import { WRAP } from "../layout";
import { Bytes } from "./bytes";
import { useHash } from "./hash";
import { Asked, Copy, Mistakes, Pick, Read, Slide, Switch, ToolPage } from "./kit";
import "./memory.css";

const SERVERS: readonly (readonly [Server, string])[] = [["redis-7.2", "Redis 7.2"], ["valkey-9.2", "Valkey 9.2"]];
const TYPES: readonly (readonly [Type, string])[] = [["string", "String"], ["hash", "Hash"], ["list", "List"], ["set", "Set"], ["zset", "Sorted set"]];
const OF: Record<Type, { items: string; value: string }> = { string: { items: "", value: "Value" }, hash: { items: "Fields in each", value: "Value" }, list: { items: "Elements in each", value: "Element" }, set: { items: "Members in each", value: "Member" }, zset: { items: "Members in each", value: "Member" } };
/** Up to how many elements are packed when nobody changed the settings. */
const PACKED: Partial<Record<Type, number>> = { hash: 512, set: 128, zset: 128 };
const num = (n: number) => Math.round(n).toLocaleString("en-US");

export function MemoryPage() {
  const [s, setS] = useState<Shape>(START);
  const both = useMemo(() => SERVERS.map(([id, name]) => ({ id, name, m: memory(s, id) })), [s]);
  const set = (to: Partial<Shape>) => setS({ ...s, ...to });
  useHash({ type: s.type, keys: String(s.keys), key: String(s.key), items: String(s.items), field: String(s.field), value: String(s.value), ...(s.numbers && { numbers: "1" }), ...(s.ttl && { ttl: "1" }) }, (was) => {
    const n = (k: string, min: number, max: number, or: number) => {
      const v = Number(was.get(k));
      return was.get(k) && Number.isFinite(v) ? Math.min(max, Math.max(min, Math.round(v))) : or;
    };
    setS({ type: TYPES.find(([t]) => t === was.get("type"))?.[0] ?? START.type, keys: n("keys", 1, 1e9, START.keys), key: n("key", 1, 1000, START.key), items: n("items", 1, 1e6, START.items), field: n("field", 1, 1000, START.field), value: n("value", 1, 1e6, START.value), numbers: was.get("numbers") === "1", ttl: was.get("ttl") === "1" });
  });

  const most = Math.max(...both.map((b) => b.m.perKey));
  const each = 2 ** Math.max(0, Math.ceil(Math.log2(most / 480)));
  // Cut into keys small enough to be packed, the same data.
  const limit = PACKED[s.type];
  const split = limit && s.items > limit && s.value <= 64 && (s.type !== "hash" || s.field <= 64) ? { ...s, keys: Math.ceil((s.keys * s.items) / limit), items: limit } : null;
  const saves = split && both[0]!.m.total - memory(split, "redis-7.2").total;

  return (
    <ToolPage slug="redis-memory" words={words} hue="var(--kind-redis)">
      <div className={`${WRAP} tl-memory`}>
        <div className="space-y-5">
          <Pick label="Type of the keys" of={TYPES} at={s.type} pick={(type) => set({ type })} className="-ml-2" />
          <Slide label="Keys" value={s.keys} min={1} max={1e9} log set={(keys) => set({ keys: Math.round(keys) })} />
          <Slide label="A key’s name" unit="bytes" value={s.key} min={1} max={1000} log set={(key) => set({ key: Math.round(key) })} />
          {s.type !== "string" && <Slide label={OF[s.type].items} value={s.items} min={1} max={1e6} log set={(items) => set({ items: Math.round(items) })} />}
          {s.type === "hash" && <Slide label="A field’s name" unit="bytes" value={s.field} min={1} max={1000} log set={(field) => set({ field: Math.round(field) })} />}
          {!s.numbers && <Slide label={OF[s.type].value} unit="bytes" value={s.value} min={1} max={1e6} log set={(value) => set({ value: Math.round(value) })} />}
          {s.numbers && <Slide label="Digits in each number" value={Math.min(18, s.value)} min={1} max={18} set={(value) => set({ value: Math.round(value) })} />}
          <div className="flex flex-wrap gap-x-8 gap-y-3 pt-1">
            <Switch on={s.numbers} set={(numbers) => set({ numbers, ...(numbers && { value: Math.min(18, s.value) }) })}>Whole numbers</Switch>
            <Switch on={s.ttl} set={(ttl) => set({ ttl })}>Keys expire</Switch>
          </div>
        </div>

        <div className="min-w-0">
          <div className="tl-chips">
            {both.map(({ id, name, m }) => (
              <section key={id} className="tl-chip-memory">
                <h2>{name}</h2>
                <p className="tl-chip-total">{bytes(m.total)}</p>
                <p className="tl-chip-says">{num(m.perKey)} bytes a key, kept as {m.encoding}</p>
                <Bytes m={m} each={each} wide={24} />
              </section>
            ))}
          </div>
          <div className="tl-bytes-key">
            <p><i data-of="data" />Your data<b>{bytes(both[0]!.m.data)}</b></p>
            <p><i data-of="kept" />What Redis keeps beside it<b>{bytes(both[0]!.m.structure)}</b></p>
            <p><i data-of="round" />Rounded up by the allocator<b>{bytes(both[0]!.m.rounding)}</b></p>
          </div>
          <p className="mt-4 text-[13.5px] leading-relaxed text-muted">The picture is one key. A square is {each === 1 ? "one byte" : `${num(each)} bytes`}, and the sums are for Redis 7.2.</p>
          {split && saves! > 0 && (
            <p className="tl-tip">These keys are too big to be packed. The same data in {num(split.keys)} keys with {limit} in each takes {bytes(both[0]!.m.total - saves!)} in Redis 7.2, {Math.round((saves! / both[0]!.m.total) * 100)}% less.</p>
          )}
          <Copy label="Copy a link to this" text={() => window.location.href} className="mt-5" />
        </div>
      </div>

      <div className="border-t border-line">
        <Read words={words} look="right" />
        <Asked words={words} look="beside" />
        <Mistakes words={words} look="rows" />
      </div>
    </ToolPage>
  );
}
