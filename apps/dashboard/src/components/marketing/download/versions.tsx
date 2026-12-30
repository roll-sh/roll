import { ArrowDownToLine } from "lucide-react";
import type { DesktopOs } from "@/lib/desktop-os";
import type { DesktopChip, DesktopDownload, LinuxKind } from "@/lib/desktop-release";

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

/** Every download there is, by system: the ones the picker leads to, all at once. */
export function EveryVersion({ downloads }: { downloads: DesktopDownload[] }) {
  return (
    <div className="grid gap-x-12 gap-y-10 md:grid-cols-3">
      {SYSTEMS.map((s) => (
        <div key={s.os}>
          <h3 className="text-[17px] font-semibold tracking-[-0.02em]">{s.name}</h3>
          <p className="mt-0.5 text-[13px] text-subtle">{s.needs}</p>
          <ul className="-mx-2.5 mt-3">
            {downloads.filter((d) => d.os === s.os).map((d) => (
              <li key={d.href}>
                <a href={d.href} className={`group flex items-center gap-3 rounded-lg px-2.5 py-2 text-[14px] transition-colors duration-150 hover:bg-fg/[0.06] ${FOCUS}`}>
                  <span className="min-w-0 flex-1 truncate">
                    {d.linux ? (d.linux === "any" ? "AppImage" : linuxOf(d)!.name) : chipOf(d).name} <span className="text-subtle">{d.linux ? chipOf(d).name : chipOf(d).note}</span>
                  </span>
                  <span className="font-mono text-[12px] text-subtle">{megabytes(d.size)}</span>
                  <ArrowDownToLine className="size-4 text-subtle transition-[color,translate] duration-150 group-hover:translate-y-0.5 group-hover:text-fg" strokeWidth={1.5} />
                </a>
              </li>
            ))}
          </ul>
        </div>
      ))}
    </div>
  );
}
