import type { Memory } from "@/lib/tools/memory";
import "./bytes.css";

/** One key, a square for each byte of it: yours, Redis's own, and what's rounded up. */
export function Bytes({ m, each, wide = 32 }: { m: Memory; each: number; wide?: number }) {
  const all = Math.max(1, Math.round(m.perKey / each));
  const share = (n: number) => Math.round((n / m.total) * all);
  const data = Math.max(1, share(m.data));
  const kept = Math.min(all, data + share(m.structure));
  const path = (from: number, to: number) => Array.from({ length: Math.max(0, to - from) }, (_, i) => `M${((from + i) % wide) * 10 + 1} ${Math.floor((from + i) / wide) * 10 + 1}h8v8h-8z`).join("");
  return (
    <svg viewBox={`0 0 ${wide * 10} ${Math.ceil(all / wide) * 10}`} className="tl-bytes" aria-hidden>
      <path d={path(0, data)} className="tl-bytes-data" />
      <path d={path(data, kept)} className="tl-bytes-kept" />
      <path d={path(kept, all)} className="tl-bytes-round" />
    </svg>
  );
}
