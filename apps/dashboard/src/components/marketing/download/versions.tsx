import { ArrowDownToLine } from "lucide-react";
import type { DesktopOs } from "@/lib/desktop-os";
import type { DesktopChip, DesktopDownload, LinuxKind } from "@/lib/desktop-release";
import { SystemMark } from "../system-marks";

export const SYSTEMS: { os: DesktopOs; name: string; needs: string }[] = [
  { os: "mac", name: "macOS", needs: "macOS 13 or later" },
  { os: "win", name: "Windows", needs: "Windows 10 or later" },
  { os: "linux", name: "Linux", needs: "A package for your system, or an AppImage for any" },
];
export const LINUXES: { kind: LinuxKind; name: string; ext: string }[] = [
  { kind: "arch", name: "Arch", ext: ".pacman" },
  { kind: "debian", name: "Debian, Ubuntu", ext: ".deb" },
  { kind: "fedora", name: "Fedora", ext: ".rpm" },
  { kind: "any", name: "Any other", ext: ".AppImage" },
];
/** Each system's chips, the usual one first. */
export const CHIPS: Record<DesktopOs, { chip: DesktopChip; name: string; note: string }[]> = {
  mac: [{ chip: "arm64", name: "Apple silicon", note: "M1 and later" }, { chip: "x64", name: "Intel", note: "Older Macs" }],
  win: [{ chip: "x64", name: "x64", note: "Intel and AMD" }, { chip: "arm64", name: "ARM64", note: "Snapdragon" }],
  linux: [{ chip: "x64", name: "x64", note: "Intel and AMD" }, { chip: "arm64", name: "ARM64", note: "aarch64" }],
};
const chipOf = (d: DesktopDownload) => CHIPS[d.os].find((c) => c.chip === d.chip)!;
const linuxOf = (d: DesktopDownload) => LINUXES.find((l) => l.kind === d.linux);

/** A download in words: "Apple silicon", "Arch, ARM64". */
export const wordsOf = (d: DesktopDownload) => {
  const linux = linuxOf(d);
  if (d.os === "mac") return chipOf(d).name;
  return `${!linux ? "Windows" : linux.kind === "any" ? "Linux" : linux.name}, ${chipOf(d).name}`;
};
/** What to type to install a Linux download from the Downloads folder. */
export function commandOf({ linux, name }: DesktopDownload): string | null {
  switch (linux) {
    case "arch": return `sudo pacman -U ~/Downloads/${name}`;
    case "debian": return `sudo apt install ~/Downloads/${name}`;
    case "fedora": return `sudo dnf install ~/Downloads/${name}`;
    case "any": return `chmod +x ~/Downloads/${name} && ~/Downloads/${name}`;
    default: return null;
  }
}

export const megabytes = (bytes: number) => `${Math.round(bytes / 1e6)} MB`;
export const FOCUS = "outline-none focus-visible:ring-2 focus-visible:ring-accent/70";

const ROW = `group flex items-center gap-3 rounded-lg px-2.5 py-2 text-[14px] transition-colors duration-150 hover:bg-fg/[0.06] ${FOCUS}`;

function Row({ file, name, note }: { file: DesktopDownload; name: string; note?: string }) {
  return (
    <a href={file.href} className={ROW}>
      <span className="min-w-0 flex-1 truncate">{name} {note && <span className="text-subtle">{note}</span>}</span>
      <span className="font-mono text-[12px] text-subtle">{megabytes(file.size)}</span>
      <ArrowDownToLine className="size-4 text-subtle transition-[color,translate] duration-150 group-hover:translate-y-0.5 group-hover:text-fg" strokeWidth={1.5} />
    </a>
  );
}

/** Every download there is, by system: the ones the picker leads to, all at once. */
export function EveryVersion({ downloads }: { downloads: DesktopDownload[] }) {
  return (
    <div className="grid gap-x-12 gap-y-10 md:grid-cols-2 lg:grid-cols-[1fr_1fr_1.7fr]">
      {SYSTEMS.map((s) => {
        const mine = downloads.filter((d) => d.os === s.os);
        return (
          <div key={s.os} className={s.os === "linux" ? "md:max-lg:col-span-2" : ""}>
            <h3 className="flex items-center gap-2 text-[17px] font-semibold tracking-[-0.02em]"><SystemMark os={s.os} className="size-4" />{s.name}</h3>
            <p className="mt-0.5 text-[13px] text-subtle">{s.needs}</p>
            {s.os === "linux" ? (
              <ul className="mt-3 max-sm:space-y-3">
                {LINUXES.map((l) => ({ ...l, files: mine.filter((d) => d.linux === l.kind) })).filter((l) => l.files.length > 0).map((l) => (
                  <li key={l.kind} className="grid items-center sm:grid-cols-[8.5rem_1fr_1fr]">
                    <span className="text-[14px]">{l.kind === "any" ? "AppImage" : l.name}</span>
                    {l.files.map((d) => <div key={d.href} className="max-sm:-mx-2.5"><Row file={d} name={chipOf(d).name} /></div>)}
                  </li>
                ))}
              </ul>
            ) : (
              <ul className="-mx-2.5 mt-3">
                {mine.map((d) => <li key={d.href}><Row file={d} name={chipOf(d).name} note={chipOf(d).note} /></li>)}
              </ul>
            )}
          </div>
        );
      })}
    </div>
  );
}
