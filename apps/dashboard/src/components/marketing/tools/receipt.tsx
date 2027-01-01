import type { ReactNode } from "react";
import "./receipt.css";

/** A till receipt: rows of a name and a sum, with a torn edge at the bottom. */
export function Receipt({ head, sub, children, className = "" }: { head: ReactNode; sub?: ReactNode; children: ReactNode; className?: string }) {
  return (
    <div className={`tl-receipt ${className}`}>
      <div className="tl-receipt-paper">
        <div className="tl-receipt-head">{head}</div>
        {sub && <div className="tl-receipt-sub">{sub}</div>}
        {children}
      </div>
    </div>
  );
}
export function Row({ name, sum, note, strong }: { name: ReactNode; sum: ReactNode; note?: ReactNode; strong?: boolean }) {
  return (
    <div className="tl-receipt-row" data-strong={strong || undefined}>
      <span>{name}{note && <small>{note}</small>}</span>
      <i aria-hidden />
      <b>{sum}</b>
    </div>
  );
}
