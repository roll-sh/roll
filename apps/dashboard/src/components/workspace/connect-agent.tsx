import { Suspense, useEffect, useState } from "react";
import { savesData } from "@/lib/early";
import { ClaudeLogo, CursorLogo, OpenAILogo } from "../agents/provider-marks";
import { AgentsLayer } from "../agents/ui/layer";
import { onDemand } from "../on-demand";

/**
 * "Connect an agent", in Home's and Connections' top bar. Its popup (connect-agent-popover.tsx) brings Base UI's
 * popover and the floating layer under it, most of what Home loaded for it: until the page is idle
 * or it's pressed this is the same button, and a press opens the popup as soon as it arrives. A
 * hover or focus only fetches it: a button that's exchanged under a finger loses the press.
 * `prominent`: nothing is connected yet, so this is the bar's first button. `footer`: the way to
 * Connections, for anywhere but there.
 */
const Popup = onDemand(() => import("./connect-agent-popover").then((m) => m.ConnectAgentPopover));

export const triggerClass = (prominent: boolean) =>
  `flex h-7 shrink-0 items-center gap-2 rounded-lg pr-1.5 pl-2.5 text-[12px] font-medium transition-[opacity,border-color] duration-150 ${
    prominent ? "bg-fg text-bg hover:opacity-90" : "border border-line-2 bg-raised text-fg inset-shadow-highlight hover:border-line-3"
  }`;

export function TriggerContent({ prominent }: { prominent: boolean }) {
  return (
    <>
      <span className="max-sm:hidden">Connect an agent</span>
      <AgentStack on={prominent ? "fg" : "raised"} />
    </>
  );
}

export function ConnectAgent({ prominent, footer = true }: { prominent: boolean; footer?: boolean }) {
  const [wanted, setWanted] = useState(false);
  const [openAtOnce, setOpenAtOnce] = useState(false);
  const [focused, setFocused] = useState(false);
  // As `useWarm` does: a few seconds after the page is up, once the browser is idle.
  useEffect(() => {
    if (savesData()) return;
    let idle = 0;
    const t = setTimeout(() => {
      if ("requestIdleCallback" in window) idle = window.requestIdleCallback(() => setWanted(true), { timeout: 4000 });
      else setWanted(true);
    }, 3000);
    return () => {
      clearTimeout(t);
      if (idle) window.cancelIdleCallback(idle);
    };
  }, []);
  const button = (
    <AgentsLayer>
      <button
        type="button"
        aria-label="Connect an agent"
        aria-haspopup="dialog"
        onPointerEnter={Popup.warm}
        onFocus={() => (setFocused(true), Popup.warm())}
        onBlur={() => setFocused(false)}
        onClick={() => (setOpenAtOnce(true), setWanted(true))}
        className={triggerClass(prominent)}
      >
        <TriggerContent prominent={prominent} />
      </button>
    </AgentsLayer>
  );
  if (!wanted) return button;
  return (
    <Suspense fallback={button}>
      <Popup prominent={prominent} footer={footer} openAtOnce={openAtOnce} focusAtOnce={focused} />
    </Suspense>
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

