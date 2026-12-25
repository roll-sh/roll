import { Check } from "lucide-react";
import type { OpenAlert } from "@/lib/apps-api";
import { btn } from "../ui";
import { since } from "./shared";

/** One open alert: what it's about, since when, and who acknowledged it (or an Ack button). */
export function AlertRow({ alert: a, busy, onAck }: { alert: OpenAlert; busy: boolean; onAck: () => void }) {
  return (
    <li className="flex flex-wrap items-center gap-2 text-[13px]">
      <span className={`size-1.5 rounded-full ${a.acked ? "bg-subtle" : "bg-danger"}`} aria-hidden />
      <span className="min-w-0 flex-1 break-words">{a.about}</span>
      {/* On a phone, under what fired (beside it, that was three words a line). */}
      <span className="flex items-center gap-2 max-sm:w-full max-sm:pl-3.5">
        <span className="text-[12px] text-subtle">{since(a.opened_at)}</span>
        {a.escalated_at !== null && !a.acked && <span className="text-[12px] text-danger">escalated</span>}
        {a.acked ? (
          <span className="inline-flex items-center gap-1 text-[12px] text-muted">
            <Check className="size-3.5" /> {a.acked.by}
          </span>
        ) : (
          <button type="button" className={btn} disabled={busy} title="Stops its escalation; it stays open until it clears" onClick={onAck}>
            Acknowledge
          </button>
        )}
      </span>
    </li>
  );
}
