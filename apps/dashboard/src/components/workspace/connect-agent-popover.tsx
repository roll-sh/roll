import { ArrowUpRight, KeyRound, Plug, ShieldCheck, Terminal, type LucideIcon } from "lucide-react";
import { Suspense, useEffect, useRef, useState } from "react";
import { AgentsLayer } from "../agents/ui/layer";
import { Popover, PopoverPopup, PopoverTitle, PopoverTrigger } from "../agents/ui/popover";
import { Link } from "../link";
import { Skeleton } from "../loading";
import { onDemand } from "../on-demand";
import type { Loaded } from "./connect-agent-body";
import { TriggerContent, triggerClass } from "./connect-agent";

/** What the prompt has the agent do, as the three stops of one line. */
const STOPS: { Icon: LucideIcon; label: string }[] = [
  { Icon: Terminal, label: "Installs the CLI" },
  { Icon: Plug, label: "Adds roll's MCP" },
  { Icon: ShieldCheck, label: "Checks both" },
];

/** The choices and the prompt, with the access client: loaded on the first hover or open. */
const Body = onDemand(() => import("./connect-agent-body").then((m) => m.ConnectAgentBody));

/**
 * The popup of "Connect an agent" (connect-agent.tsx is the button until this loads): one prompt to paste into a coding agent, which then
 * installs the roll CLI, signs it in and adds roll's MCP server to itself (lib/setup-prompt.ts).
 * Copying makes a scoped token for it (what it may do and for how long are chosen here) and puts
 * it in the prompt; the token is in no other place, and gone from here when the popup closes.
 * `prominent`: nothing is connected yet, so this is the bar's first button.
 */
export function ConnectAgentPopover({ prominent, footer, openAtOnce, focusAtOnce }: { prominent: boolean; footer: boolean; openAtOnce: boolean; focusAtOnce: boolean }) {
  // Pressed on the light button before this code arrived: open from the start.
  const [open, setOpen] = useState(openAtOnce);
  const trigger = useRef<HTMLButtonElement>(null);
  // Counts opens and closes: each mounts the body afresh, so a closed popup forgets its prompt.
  const [turn, setTurn] = useState(0);
  const [loaded, setLoaded] = useState<Loaded | null>(null);
  const popup = useRef<HTMLDivElement>(null);

  const toggle = (next: boolean) => {
    setOpen(next);
    setTurn((n) => n + 1);
  };
  // Focused on the light button when this took its place: the focus stays on the button.
  useEffect(() => {
    if (focusAtOnce) trigger.current?.focus();
    // eslint-disable-next-line react-hooks/exhaustive-deps -- only as it takes the light button's place
  }, []);

  return (
    <AgentsLayer>
      <Popover open={open} onOpenChange={toggle}>
        <PopoverTrigger ref={trigger} aria-label="Connect an agent" onPointerEnter={Body.warm} onFocus={Body.warm} className={triggerClass(prominent)}>
          <TriggerContent prominent={prominent} />
        </PopoverTrigger>
        <PopoverPopup ref={popup} align="end" sideOffset={8} className="w-[min(24rem,calc(100vw-1rem))] flex-col overflow-y-auto rounded-xl">
          <div className="px-4 pt-4 pb-3.5">
            <PopoverTitle className="text-[14px] font-semibold tracking-[-0.015em]">Connect an agent</PopoverTitle>
            <p className="mt-1 text-[12.5px] leading-[1.5] text-muted">One prompt for Claude Code, Codex, Cursor or any agent with a terminal. Paste it and the agent does the rest.</p>
            <ol className="mt-3.5 grid grid-cols-3">
              {STOPS.map(({ Icon, label }, i) => (
                <li key={label} className="relative flex flex-col items-center gap-1.5 text-center">
                  {/* The line the three stops sit on, from this stop to the next. */}
                  {i > 0 && <i aria-hidden className="absolute top-4 right-1/2 left-[-50%] h-px bg-line-2" />}
                  <span className="relative grid size-8 place-items-center rounded-lg border border-line-2 bg-raised text-fg inset-shadow-highlight">
                    <Icon className="size-4" strokeWidth={1.5} />
                  </span>
                  <span className="text-[11px] text-muted">{label}</span>
                </li>
              ))}
            </ol>
          </div>

          <Suspense fallback={<BodyLoading />}>
            <Body key={turn} popup={popup} loaded={loaded} onLoaded={setLoaded} />
          </Suspense>
          {footer && <Link
            href="/dashboard/access"
            onClick={() => toggle(false)}
            className="flex items-center gap-2 border-t border-line px-4 py-2.5 text-[11.5px] text-muted transition-colors duration-150 hover:text-fg"
          >
            <KeyRound className="size-3.5 text-subtle" />
            Everything that&apos;s connected
            <ArrowUpRight className="ml-auto size-3.5 text-subtle" />
          </Link>}
        </PopoverPopup>
      </Popover>
    </AgentsLayer>
  );
}


/** The body's place while its code loads, as while the catalogue does. */
function BodyLoading() {
  return (
    <div className="border-t border-line px-4 py-3.5">
      <h3 className="text-[11px] font-medium text-subtle">What it may do</h3>
      <div className="mt-2 space-y-2">
        <Skeleton className="h-11 w-full rounded-lg" />
        <Skeleton className="h-11 w-full rounded-lg" />
      </div>
    </div>
  );
}
