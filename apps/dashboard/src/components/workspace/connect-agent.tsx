import { ArrowUpRight, KeyRound, Plug, ShieldCheck, Terminal, type LucideIcon } from "lucide-react";
import { Suspense, useRef, useState } from "react";
import { ClaudeLogo, CursorLogo, OpenAILogo } from "../agents/provider-logos";
import { AgentsLayer } from "../agents/ui/layer";
import { Popover, PopoverPopup, PopoverTitle, PopoverTrigger } from "../agents/ui/popover";
import { Link } from "../link";
import { Skeleton } from "../loading";
import { onDemand } from "../on-demand";
import type { Loaded } from "./connect-agent-body";

/** What the prompt has the agent do, as the three stops of one line. */
const STOPS: { Icon: LucideIcon; label: string }[] = [
  { Icon: Terminal, label: "Installs the CLI" },
  { Icon: Plug, label: "Adds roll's MCP" },
  { Icon: ShieldCheck, label: "Checks both" },
];

/** The choices and the prompt, with the access client: loaded on the first hover or open. */
const Body = onDemand(() => import("./connect-agent-body").then((m) => m.ConnectAgentBody));

/**
 * "Connect an agent", in Home's top bar: one prompt to paste into a coding agent, which then
 * installs the roll CLI, signs it in and adds roll's MCP server to itself (lib/setup-prompt.ts).
 * Copying makes a scoped token for it (what it may do and for how long are chosen here) and puts
 * it in the prompt; the token is in no other place, and gone from here when the popup closes.
 * `prominent`: nothing is connected yet, so this is the bar's first button.
 */
export function ConnectAgent({ prominent }: { prominent: boolean }) {
  const [open, setOpen] = useState(false);
  // Counts opens and closes: each mounts the body afresh, so a closed popup forgets its prompt.
  const [turn, setTurn] = useState(0);
  const [loaded, setLoaded] = useState<Loaded | null>(null);
  const popup = useRef<HTMLDivElement>(null);

  const toggle = (next: boolean) => {
    setOpen(next);
    setTurn((n) => n + 1);
  };

  return (
    <AgentsLayer>
      <Popover open={open} onOpenChange={toggle}>
        <PopoverTrigger
          aria-label="Connect an agent"
          onPointerEnter={Body.warm}
          onFocus={Body.warm}
          className={`flex h-7 shrink-0 items-center gap-2 rounded-lg pr-1.5 pl-2.5 text-[12px] font-medium transition-[opacity,border-color] duration-150 ${
            prominent ? "bg-fg text-bg hover:opacity-90" : "border border-line-2 bg-raised text-fg inset-shadow-highlight hover:border-line-3"
          }`}
        >
          <span className="max-sm:hidden">Connect an agent</span>
          <AgentStack on={prominent ? "fg" : "raised"} />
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
          <Link
            href="/dashboard/access"
            onClick={() => toggle(false)}
            className="flex items-center gap-2 border-t border-line px-4 py-2.5 text-[11.5px] text-muted transition-colors duration-150 hover:text-fg"
          >
            <KeyRound className="size-3.5 text-subtle" />
            Tokens, approvals and the audit log
            <ArrowUpRight className="ml-auto size-3.5 text-subtle" />
          </Link>
        </PopoverPopup>
      </Popover>
    </AgentsLayer>
  );
}


/** The agents a prompt is for, as their marks one over the next. */
function AgentStack({ on }: { on: "fg" | "raised" }) {
  // Each chip is parted from the one under it by the button's own colour.
  const chip = on === "fg" ? "border-fg bg-bg text-fg" : "border-raised bg-fg/[0.1] text-fg";
  return (
    <span aria-hidden className="flex items-center pl-1">
      {[ClaudeLogo, OpenAILogo, CursorLogo].map((Logo, i) => (
        <span key={i} className={`-ml-1 grid size-[18px] place-items-center rounded-full border-[1.5px] ${chip}`}>
          <Logo className="size-2.5" />
        </span>
      ))}
    </span>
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
