import { ChevronRight } from "lucide-react";
import type { ReactNode } from "react";
import type { Desk } from "./desk";
import type { Stands } from "./alerts-model";

/** One thing it does about trouble. `item` is its name in the address. */
export function Part({ item, title, says, children }: { item: string; title: string; says?: ReactNode; children: ReactNode }) {
  return (
    <section className="al-part" data-item={item}>
      <h2>{title}</h2>
      {says && <p>{says}</p>}
      {children}
    </section>
  );
}

/** One of its checks or jobs: how it stands, and pressed, all of it. */
export function Row({ desk, item, name, says, stands, children }: { desk: Desk; item: string; name: string; says: string; stands: Stands; children: ReactNode }) {
  const open = desk.asked.item === item;
  return (
    <li data-item={item} data-open={open || undefined} data-tone={stands.tone === "failed" ? "bad" : undefined}>
      <div>
        <i className="ap-dot" data-tone={stands.tone} />
        <button type="button" className="ap-what" aria-expanded={open} onClick={() => desk.go({ item: open ? null : item })}>
          <strong>{name}</strong>
          <small title={says}>{says}</small>
        </button>
        <span className="ap-went">
          <b>{stands.says}</b>
        </span>
        <span className="ap-do">{!open && <ChevronRight />}</span>
      </div>
      {open && <div className="ap-within">{children}</div>}
    </li>
  );
}
