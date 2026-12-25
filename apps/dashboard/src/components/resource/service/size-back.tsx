import { useRef, useState } from "react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { appsApi, type Quote, type Run } from "@/lib/apps-api";
import { useKnown } from "@/lib/known";
import { money } from "../spend";
import { Button } from "../states";
import type { Hand } from "./desk";
import { sizeSaid, type Fix } from "./model";
import { envName } from "./words";

/** Asks once before a size goes back to what it was, and says what that costs and what goes live with it. */
export function SizeBack({ desk, fix: { field, to, from, name } }: { desk: Hand; fix: Extract<Fix, { do: "size" }> }) {
  const { app, act, needs } = desk;
  const [open, setOpen] = useState(false);
  /** Opened with Enter, it isn't answered by the same key. */
  const question = useRef<HTMLDivElement>(null);
  const run = { ...app.service.value?.run, ...app.env.value?.run } as Run;
  const [then, now] = [useMonth(run, field, to, open), useMonth(run, field, from, open)];
  const waits = needs.find((n) => n.id === "waits")?.text;
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger render={<Button data-main="" disabled={!!app.acting} />}>{app.acting === "size" ? "One moment…" : name}</PopoverTrigger>
      <PopoverPopup align="end" sideOffset={7} className="ap-ask" ref={question} initialFocus={question}>
        <span>{field === "max_instances" ? "The most that run at once" : "Each instance"}, in {envName(app.name)}</span>
        <strong>
          {sizeSaid(field, from)} to {sizeSaid(field, to)}
        </strong>
        <p>The version that&apos;s live starts again with it. No build, so it takes seconds.</p>
        {then && now && (
          <p>
            {then.fixed ? `${money(then.usd)} a month` : `At most ${money(then.usd)} a month`}, {money(then.usd) === money(now.usd) ? "the same as now" : `${money(now.usd)} as it is`}.
          </p>
        )}
        {waits && <p>What waits for a deploy goes live too: {waits}</p>}
        <Button
          data-main=""
          onClick={() => {
            setOpen(false);
            void act.size(field, to);
          }}
        >
          {name}
        </Button>
      </PopoverPopup>
    </Popover>
  );
}

/** What it costs a month with that size, once somebody asks. */
function useMonth(run: Run, field: keyof Run, n: number, open: boolean) {
  const sized = { ...run, [field]: n, schedule_scale: undefined };
  const { value } = useKnown<Quote>(open ? `/v1/apps/quote:${field}:${n}:${run.cpu}:${run.memory_mb}:${run.min_instances}:${run.max_instances}:${JSON.stringify(run.sidecars ?? [])}` : null, { read: () => appsApi.quote(sized) });
  return value && { usd: value.month.most, fixed: value.month.least === value.month.most };
}
