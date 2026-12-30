/** The desktop app's newest release, as its feed's `latest.json` says (apps/desktop/scripts/feed.ts). */
import { GITHUB_REPO } from "./own-stars";

export type DesktopOs = "mac" | "win" | "linux";
export type DesktopFile = { name: string; size: number };
export type DesktopRelease = { version: string; files: DesktopFile[] };

/** What each download is, by how its file's name ends. The first of a system is its usual one. */
const KINDS: { os: DesktopOs; ends: string; label: string; detail: string }[] = [
  { os: "mac", ends: "-mac-arm64.dmg", label: "Apple silicon", detail: "M1 and later" },
  { os: "mac", ends: "-mac-x64.dmg", label: "Intel", detail: "Older Macs" },
  { os: "win", ends: "-win-x64.exe", label: "x64", detail: "Most PCs" },
  { os: "win", ends: "-win-arm64.exe", label: "ARM64", detail: "Snapdragon PCs" },
  { os: "linux", ends: "-linux-x86_64.AppImage", label: "AppImage", detail: "x64" },
  { os: "linux", ends: "-linux-amd64.deb", label: "Debian, Ubuntu", detail: "x64" },
  { os: "linux", ends: "-linux-arm64.AppImage", label: "AppImage", detail: "ARM64" },
  { os: "linux", ends: "-linux-arm64.deb", label: "Debian, Ubuntu", detail: "ARM64" },
];

export type DesktopDownload = { os: DesktopOs; label: string; detail: string; href: string; size: number };

export function desktopDownloads({ version, files }: DesktopRelease): DesktopDownload[] {
  return KINDS.flatMap(({ os, ends, label, detail }) => {
    const file = files.find((f) => f.name.endsWith(ends));
    if (!file) return [];
    return { os, label, detail, size: file.size, href: `https://github.com/${GITHUB_REPO}/releases/download/desktop-v${version}/${file.name}` };
  });
}

/** The computer a browser runs on; null on a phone or a tablet, which the app isn't for. */
export function desktopOs(userAgent: string, touchPoints = 0): DesktopOs | null {
  if (/iPhone|iPad|Android/.test(userAgent)) return null;
  // An iPad says it's a Mac; no Mac has a touch screen.
  if (/Macintosh/.test(userAgent)) return touchPoints > 1 ? null : "mac";
  if (/Windows/.test(userAgent)) return "win";
  return /Linux|X11/.test(userAgent) ? "linux" : null;
}

/** `latest.json`, or null when it isn't what the feed writes. */
export function parseRelease(raw: unknown): DesktopRelease | null {
  const r = raw as DesktopRelease | null;
  if (typeof r?.version !== "string" || !/^\d+\.\d+\.\d+$/.test(r.version) || !Array.isArray(r.files)) return null;
  const files = r.files.filter((f) => typeof f?.name === "string" && /^roll-[\w.-]+$/.test(f.name) && typeof f.size === "number");
  return files.length ? { version: r.version, files: files.map(({ name, size }) => ({ name, size })) } : null;
}
