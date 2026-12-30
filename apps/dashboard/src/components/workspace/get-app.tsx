import { useLocation } from "@tanstack/react-router";
import { X } from "lucide-react";
import { useEffect, useState } from "react";
import { Link } from "@/components/link";
import { useDocked } from "@/lib/bots-panel";
import { closeOffer, offersApp } from "@/lib/desktop-app-here";
import { SYSTEM, type DesktopOs } from "@/lib/desktop-os";
import { AppScene } from "./app-scene";
import { ComputerMark } from "./computer-mark";

const COMPUTER: Record<DesktopOs, string> = { mac: "Mac", win: "PC", linux: "Linux computer" };

/**
 * The desktop app, offered in Home's corner to somebody who doesn't use it on this computer yet
 * (lib/desktop-app-here.ts): what it does there, drawn on their own system, and the download. It
 * floats, so nothing moves when it comes, and the page ends below it, so it hides nothing for good.
 * A bot's panel beside the page has that corner while it's open; in a narrow window the account menu has the app.
 */
export function GetApp() {
  const [os, setOs] = useState<DesktopOs | null>(null);
  const docked = useDocked(useLocation({ select: (l) => l.pathname }));
  useEffect(() => {
    let live = true;
    offersApp().then((here) => live && setOs(here), () => {});
    return () => {
      live = false;
    };
  }, []);
  if (!os || docked) return null;
  return (
    <>
      <div aria-hidden className="hidden h-88 min-[1100px]:block" />
      <aside aria-label="Desktop app" className="pop pop-in fixed right-8 bottom-8 z-10 hidden w-[320px] overflow-hidden rounded-2xl [--pop-from:12px] min-[1100px]:block">
        <AppScene os={os} />
        <div className="border-t border-line p-4">
          <div className="flex items-start">
            <h2 className="flex-1 text-[16px] font-semibold tracking-[-0.03em]">Get roll on your {COMPUTER[os]}</h2>
            <button
              type="button"
              aria-label="Don't offer the app again"
              onClick={() => {
                closeOffer();
                setOs(null);
              }}
              className="-mt-1 -mr-1.5 grid size-7 shrink-0 place-items-center rounded-md text-subtle transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg"
            >
              <X className="size-3.5" />
            </button>
          </div>
          <p className="mt-0.5 text-[13px] leading-snug text-pretty text-muted">Your projects and agents in their own app. It tells you when an agent needs you.</p>
          <Link href="/download" className="mt-4 flex h-9 items-center justify-center gap-2 rounded-lg bg-fg text-[13px] font-medium text-bg transition-opacity duration-150 hover:opacity-90">
            <ComputerMark os={os} className="size-4" />
            Download for {SYSTEM[os]}
          </Link>
        </div>
      </aside>
    </>
  );
}
