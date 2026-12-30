/** The desktop app's newest release, as its feed's `latest.json` says (apps/desktop/scripts/feed.ts). */
import { GITHUB_REPO } from "./own-stars";

export type DesktopOs = "mac" | "win" | "linux";
export type DesktopChip = "arm64" | "x64";
/** How a Linux takes the app: its own package, or the file that runs on any. */
export type LinuxKind = "arch" | "debian" | "fedora" | "any";
export type DesktopFile = { name: string; size: number };
export type DesktopRelease = { version: string; files: DesktopFile[] };

/** What each download is, by how its file's name ends. The first of a system is its usual one. */
const KINDS: { os: DesktopOs; ends: string; chip: DesktopChip; linux?: LinuxKind }[] = [
  { os: "mac", ends: "-mac-arm64.dmg", chip: "arm64" },
  { os: "mac", ends: "-mac-x64.dmg", chip: "x64" },
  { os: "win", ends: "-win-x64.exe", chip: "x64" },
  { os: "win", ends: "-win-arm64.exe", chip: "arm64" },
  { os: "linux", ends: "-linux-x86_64.AppImage", chip: "x64", linux: "any" },
  { os: "linux", ends: "-linux-arm64.AppImage", chip: "arm64", linux: "any" },
  { os: "linux", ends: "-linux-x64.pacman", chip: "x64", linux: "arch" },
  { os: "linux", ends: "-linux-aarch64.pacman", chip: "arm64", linux: "arch" },
  { os: "linux", ends: "-linux-amd64.deb", chip: "x64", linux: "debian" },
  { os: "linux", ends: "-linux-arm64.deb", chip: "arm64", linux: "debian" },
  { os: "linux", ends: "-linux-x86_64.rpm", chip: "x64", linux: "fedora" },
  { os: "linux", ends: "-linux-aarch64.rpm", chip: "arm64", linux: "fedora" },
];

export type DesktopDownload = { os: DesktopOs; chip: DesktopChip; linux?: LinuxKind; name: string; href: string; size: number };

export function desktopDownloads({ version, files }: DesktopRelease): DesktopDownload[] {
  return KINDS.flatMap(({ ends, ...kind }) => {
    const file = files.find((f) => f.name.endsWith(ends));
    if (!file) return [];
    return { ...kind, name: file.name, size: file.size, href: `https://github.com/${GITHUB_REPO}/releases/download/desktop-v${version}/${file.name}` };
  });
}

/** The system's download for that chip and that Linux; the nearest there is when a release hasn't got it. */
export function pickDownload(all: DesktopDownload[], os: DesktopOs, chip: DesktopChip | null, linux: LinuxKind): DesktopDownload | undefined {
  const own = all.filter((d) => d.os === os);
  const kind = own.filter((d) => !d.linux || d.linux === linux);
  const from = kind.length ? kind : own;
  return from.find((d) => d.chip === chip) ?? from[0];
}

/** The computer a browser runs on; null on a phone or a tablet, which the app isn't for. Uses nothing outside itself: the page's head runs its text (`OS_MARK`). */
export function desktopOs(userAgent: string, touchPoints = 0): DesktopOs | null {
  if (/iPhone|iPad|Android/.test(userAgent)) return null;
  // An iPad says it's a Mac; no Mac has a touch screen.
  if (/Macintosh/.test(userAgent)) return touchPoints > 1 ? null : "mac";
  if (/Windows/.test(userAgent)) return "win";
  return /Linux|X11/.test(userAgent) ? "linux" : null;
}

/** The Linux a browser names. Most name none, and then it's any. */
export function linuxKind(userAgent: string): LinuxKind {
  if (/Ubuntu|Debian/i.test(userAgent)) return "debian";
  if (/Fedora/i.test(userAgent)) return "fedora";
  return /Arch ?Linux|Manjaro/i.test(userAgent) ? "arch" : "any";
}

/**
 * The computer's chip, where the browser says it: Chrome and its kin do when asked. Safari and
 * Firefox don't, and every Mac calls itself Intel in its user agent, so there it's null.
 */
export async function desktopChip(nav: Navigator): Promise<DesktopChip | null> {
  const data = (nav as { userAgentData?: { getHighEntropyValues?: (hints: string[]) => Promise<{ architecture?: string }> } }).userAgentData;
  const said = await data?.getHighEntropyValues?.(["architecture"]).catch(() => null);
  if (said?.architecture === "arm") return "arm64";
  if (said?.architecture === "x86") return "x64";
  return /aarch64|arm64/i.test(nav.userAgent) ? "arm64" : null;
}

/** `latest.json`, or null when it isn't what the feed writes. */
export function parseRelease(raw: unknown): DesktopRelease | null {
  const r = raw as DesktopRelease | null;
  if (typeof r?.version !== "string" || !/^\d+\.\d+\.\d+$/.test(r.version) || !Array.isArray(r.files)) return null;
  const files = r.files.filter((f) => typeof f?.name === "string" && /^roll-[\w.-]+$/.test(f.name) && typeof f.size === "number");
  return files.length ? { version: r.version, files: files.map(({ name, size }) => ({ name, size })) } : null;
}
