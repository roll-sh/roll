import { HorizonMark } from "@roll/brand";
import { Calendar, Folder, Globe, Mail, Music, Terminal, type LucideIcon } from "lucide-react";
import type { DesktopOs } from "@/lib/desktop-os";
import { SystemMark } from "../marketing/system-marks";

/** The app's icon as a computer shows it: Horizon on the ink tile (apps/desktop/scripts/icons.ts), in light mode too. */
function AppIcon({ size }: { size: number }) {
  return (
    <span className="grid shrink-0 place-items-center rounded-[24%] bg-black text-white shadow-[inset_0_0_0_1px_rgb(255_255_255/0.14),0_4px_12px_-4px_rgb(0_0_0/0.6)]" style={{ width: size, height: size }}>
      <HorizonMark size={Math.round(size * 0.6)} interactive={false} label="" />
    </span>
  );
}

/** Another app beside it. */
const Other = ({ icon: Icon, size }: { icon: LucideIcon; size: number }) => (
  <span className="grid shrink-0 place-items-center rounded-[24%] bg-fg/[0.08] text-fg/45" style={{ width: size, height: size }}>
    <Icon className={size > 30 ? "size-4" : "size-3.5"} strokeWidth={1.5} />
  </span>
);

const BAR = "bg-popover/85 text-fg backdrop-blur-md";
/** After the card has come: the notification, and with it the dot on the icon. */
const TOLD = { animationDelay: "0.7s" };

/**
 * The visitor's own computer, drawn small, at the moment the app is for: an agent waits, so the
 * system says it in the app's words (apps/desktop/src/main/status.ts, `noticeFor`) and roll's icon
 * has its dot. The bar and its logo are the system's: a menu bar and a dock, or a taskbar.
 */
export function AppScene({ os }: { os: DesktopOs }) {
  const win = os === "win";
  const clock = <span className="text-[10px] font-medium tabular-nums">9:41</span>;
  const dot = <i className="arrive absolute -top-[3px] -right-[3px] size-3 rounded-full border-2 border-popover bg-accent" style={TOLD} />;
  return (
    <div aria-hidden className="relative h-[184px] overflow-hidden bg-panel-2 select-none dark:bg-raised">
      <HorizonMark size={330} interactive={false} label="" className={`absolute left-1/2 -translate-x-1/2 opacity-[0.07] ${win ? "-top-[30px]" : "top-[34px]"}`} />
      {!win && (
        <div className={`absolute inset-x-0 top-0 flex h-[22px] items-center gap-3 px-3 text-[10px] ${BAR}`}>
          <SystemMark os={os} className="size-3" />
          {os === "mac" && <span className="font-semibold">roll</span>}
          <span className="ml-auto">{clock}</span>
        </div>
      )}
      <div
        className={`pop pop-in absolute flex w-[216px] items-center gap-2.5 rounded-xl p-2.5 ${win ? "right-3 bottom-[50px] [--pop-from:8px]" : os === "mac" ? "top-8 right-3" : "top-8 left-[calc(50%-108px)]"}`}
        style={TOLD}
      >
        <AppIcon size={30} />
        <span className="min-w-0 leading-tight">
          <span className="block text-[11.5px] font-semibold">Approval needed</span>
          <span className="mt-0.5 block truncate text-[11px] text-muted">Checkout fix: land it on main?</span>
        </span>
      </div>
      {win ? (
        <div className={`absolute inset-x-0 bottom-0 flex h-[40px] items-center justify-center gap-2 border-t border-line ${BAR}`}>
          <SystemMark os="win" className="mx-1 size-[18px]" />
          <Other icon={Folder} size={26} />
          <Other icon={Globe} size={26} />
          <span className="relative">
            <AppIcon size={28} />
            {dot}
          </span>
          <Other icon={Mail} size={26} />
          <span className="absolute right-3">{clock}</span>
        </div>
      ) : (
        <div className={`absolute bottom-3 left-1/2 flex -translate-x-1/2 items-center gap-2 rounded-[17px] border border-line-2 p-2 ${BAR}`}>
          <Other icon={Folder} size={34} />
          <Other icon={Mail} size={34} />
          <span className="relative">
            <AppIcon size={42} />
            {dot}
          </span>
          <Other icon={os === "mac" ? Calendar : Terminal} size={34} />
          <Other icon={Music} size={34} />
        </div>
      )}
    </div>
  );
}
