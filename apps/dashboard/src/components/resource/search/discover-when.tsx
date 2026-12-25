import { useState } from "react";
import { Check, ChevronDown } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { localTime } from "@/lib/search-discover";
import type { TimeRange } from "@/lib/search-docs";
import { Button } from "../states";
import { LASTS } from "./documents-view";

const [ALL, ...REST] = LASTS;
/** What the field shows, in the zone the documents are shown in. */
const typed = (ms: number, zone: string) => localTime(ms, zone).slice(0, 16).replace(" ", "T");
const meant = (v: FormDataEntryValue | null, zone: string) => (typeof v === "string" && v ? new Date(zone === "UTC" ? `${v}Z` : v).getTime() : NaN);
const said = (ms: number, zone: string) => new Intl.DateTimeFormat("en-US", { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit", hourCycle: "h23", timeZone: zone }).format(ms);

/** From when until when, chosen as in a service's logs. */
export function When({ range, zone, pick }: { range: TimeRange; zone: string; pick: (r: TimeRange) => void }) {
  const [open, show] = useState(false);
  const [wrong, say] = useState("");
  const some = "gte" in range ? range : undefined;
  const last = "gte" in range ? undefined : (range.last ?? "");
  const choose = (to: TimeRange) => {
    show(false);
    pick(to);
  };
  return (
    <Popover open={open} onOpenChange={(to) => (say(""), show(to))}>
      <PopoverTrigger className="ap-pick" data-on={some || undefined} aria-label="When">
        <span>{some ? `${said(some.gte, zone)} to ${said(some.lt, zone)}` : (LASTS.find(([v]) => v === last)?.[1] ?? `Last ${last}`)}</span>
        <ChevronDown />
      </PopoverTrigger>
      <PopoverPopup align="end" sideOffset={6} className="ap-when se-when">
        {[...REST, ALL].map(([v, name]) => (
          <button type="button" key={v} aria-pressed={v === last} onClick={() => choose({ last: v || null })}>
            {name}
            {v === last && <Check />}
          </button>
        ))}
        <form
          onSubmit={(e) => {
            e.preventDefault();
            const at = new FormData(e.currentTarget);
            const [gte, lt] = [meant(at.get("from"), zone), meant(at.get("to"), zone)];
            if (!(gte < lt)) return say("The first time has to be before the second.");
            choose({ gte, lt });
          }}
        >
          <label>
            From
            <input type="datetime-local" name="from" required defaultValue={typed(some?.gte ?? Date.now() - 3_600_000, zone)} />
          </label>
          <label>
            To
            <input type="datetime-local" name="to" required defaultValue={typed(some?.lt ?? Date.now(), zone)} />
          </label>
          {wrong && <p role="alert">{wrong}</p>}
          <Button type="submit">Show it</Button>
        </form>
      </PopoverPopup>
    </Popover>
  );
}
