import { Download } from "lucide-react";
import { useSyncExternalStore } from "react";
import { linuxDistro, type DesktopOs } from "@/lib/desktop-os";
import { LinuxMark } from "../linux-marks";
import { SystemMark } from "../marketing/system-marks";

const never = () => () => {};
const useOwnDistro = () => useSyncExternalStore(never, () => linuxDistro(navigator.userAgent), () => null);

/** Their computer's logo; on Linux the distribution's own, where the browser names it. */
export function ComputerMark({ os, className }: { os: DesktopOs; className?: string }) {
  const distro = useOwnDistro();
  return os === "linux" && distro ? <LinuxMark distro={distro} className={className} /> : <SystemMark os={os} className={className} />;
}

/** The end of a download's row; on a Linux whose browser doesn't name it, the ones with a package of their own. */
export function DownloadEnd({ os }: { os: DesktopOs }) {
  const distro = useOwnDistro();
  if (os !== "linux" || distro) return <Download className="size-3.5 text-subtle" />;
  return (
    <span className="flex items-center gap-1.5">
      <LinuxMark distro="arch" className="size-3" />
      <LinuxMark distro="debian" className="size-3" />
      <LinuxMark distro="fedora" className="size-3" />
    </span>
  );
}
