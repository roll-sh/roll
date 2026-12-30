import { Suspense, useSyncExternalStore } from "react";
import { Link } from "@/components/link";
import { SYSTEM, type DesktopOs } from "@/lib/desktop-os";
import { onDemand } from "../on-demand";

// The logos' shapes are heavy: they come when somebody reaches for the menu, never with every page.
const ComputerMark = onDemand(() => import("./computer-mark").then((m) => m.ComputerMark));
const DownloadEnd = onDemand(() => import("./computer-mark").then((m) => m.DownloadEnd));
export const warmDownloadApp = () => (ComputerMark.warm(), DownloadEnd.warm());

const never = () => () => {};
const ownOs = () => (document.documentElement.dataset.os as DesktopOs | undefined) ?? null;

/** The account menu's download: the app for the computer they're on. Nothing on a phone, nor in the app itself. */
export function DownloadApp({ open, className, onPick }: { open: boolean; className: string; onPick: () => void }) {
  const os = useSyncExternalStore(never, ownOs, () => null);
  if (!os) return null;
  return (
    <>
      <div className="my-1 h-px bg-line" />
      <Link href="/download" onClick={onPick} className={className}>
        <span className="size-3.5 shrink-0">
          <Suspense>{(open || ComputerMark.here()) && <ComputerMark os={os} className="size-3.5" />}</Suspense>
        </span>
        <span className="flex-1">Download for {SYSTEM[os]}</span>
        <Suspense>{(open || DownloadEnd.here()) && <DownloadEnd os={os} />}</Suspense>
      </Link>
      <div className="my-1 h-px bg-line" />
    </>
  );
}
