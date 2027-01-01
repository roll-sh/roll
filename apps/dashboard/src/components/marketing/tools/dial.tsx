import { useMemo, type ReactNode } from "react";
import type { Cron } from "@/lib/tools/cron";
import "./dial.css";

/** A day as a clock face with 24 hours on it, midnight at the top: a mark for each time the job runs. */
export function Dial({ cron, next, children }: { cron: Cron | null; next?: number; children?: ReactNode }) {
  const at = useMemo(() => {
    const all = cron ? cron.fields[1]!.values.flatMap((h) => cron.fields[0]!.values.map((m) => h * 60 + m)) : [];
    // Closer than this the marks would be one line anyway.
    return all.length > 288 ? all.filter((_, i) => i % Math.ceil(all.length / 288) === 0) : all;
  }, [cron]);
  const turn = (min: number) => `rotate(${(min / 1440) * 360} 100 100)`;
  return (
    <div className="tl-dial">
      <svg viewBox="0 0 200 200" aria-hidden>
        <circle cx="100" cy="100" r="98" className="tl-dial-face" />
        {Array.from({ length: 24 }, (_, h) => <line key={h} x1="100" x2="100" y1="7" y2={h % 6 ? 11 : 15} transform={turn(h * 60)} className="tl-dial-tick" />)}
        {at.map((m) => <line key={m} x1="100" x2="100" y1="20" y2={at.length > 60 ? 29 : 33} transform={turn(m)} className="tl-dial-run" strokeWidth={at.length > 60 ? 1 : 3.5} />)}
        {[0, 6, 12, 18].map((h) => <text key={h} x={100 + Math.sin((h / 24) * 2 * Math.PI) * 77} y={103.5 - Math.cos((h / 24) * 2 * Math.PI) * 77} textAnchor="middle" className="tl-dial-hour">{h}</text>)}
        {next !== undefined && <g className="tl-dial-hand" style={{ transform: `rotate(${(next / 1440) * 360}deg)` }}><line x1="100" x2="100" y1="62" y2="36" /></g>}
      </svg>
      <div className="tl-dial-says">{children}</div>
    </div>
  );
}
