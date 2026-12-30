import { Download } from "lucide-react";
import { useSyncExternalStore } from "react";
import { Link } from "@/components/link";
import type { DesktopOs } from "@/lib/desktop-os";
import { linuxDistro } from "@/lib/linux-distro";
import { LinuxMark } from "../linux-marks";
import { SystemMark } from "../marketing/system-marks";

export const SYSTEM: Record<DesktopOs, string> = { mac: "Mac", win: "Windows", linux: "Linux" };

const never = () => () => {};
const ownOs = () => (document.documentElement.dataset.os as DesktopOs | undefined) ?? null;
const useOwnDistro = () => useSyncExternalStore(never, () => linuxDistro(navigator.userAgent), () => null);

/** Their computer's logo; on Linux the distribution's own, where the browser names it. */
export function ComputerMark({ os, className }: { os: DesktopOs; className?: string }) {
  const distro = useOwnDistro();
  return os === "linux" && distro ? <LinuxMark distro={distro} className={className} /> : <SystemMark os={os} className={className} />;
}

/** The account menu's download: the app for the computer they're on. Its code comes when somebody reaches for the menu. */
export function DownloadApp({ className, onPick }: { className: string; onPick: () => void }) {
  const os = useSyncExternalStore(never, ownOs, () => null);
  const distro = useOwnDistro();
  if (!os) return null;
  return (
    <>
      <div className="my-1 h-px bg-line" />
      <Link href="/download" onClick={onPick} className={className}>
        <ComputerMark os={os} className="size-3.5" />
        <span className="flex-1">Download for {SYSTEM[os]}</span>
        {os === "linux" && !distro ? (
          // Which Linux isn't known: the ones with a package of their own.
          <span className="flex items-center gap-1.5">
            <LinuxMark distro="arch" className="size-3" />
            <LinuxMark distro="debian" className="size-3" />
            <LinuxMark distro="fedora" className="size-3" />
          </span>
        ) : (
          <Download className="size-3.5 text-subtle" />
        )}
      </Link>
      <div className="my-1 h-px bg-line" />
    </>
  );
}
