import { expect, it } from "vitest";
import { desktopOs } from "./desktop-os";
import { desktopChip, desktopDownloads, linuxKind, parseRelease, pickDownload } from "./desktop-release";
import { linuxDistro } from "./linux-distro";

const NAMES = [
  "mac-arm64.dmg", "mac-x64.dmg", "win-x64.exe", "win-arm64.exe",
  "linux-x86_64.AppImage", "linux-arm64.AppImage", "linux-x64.pacman", "linux-aarch64.pacman",
  "linux-amd64.deb", "linux-arm64.deb", "linux-x86_64.rpm", "linux-aarch64.rpm",
];
const release = (names: string[]) => parseRelease({ version: "0.1.0", files: names.map((n) => ({ name: `roll-0.1.0-${n}`, size: 1 })) })!;

it("a release's files become a download for each system, from that version's own release", () => {
  const all = desktopDownloads(release(NAMES));
  expect(all).toHaveLength(NAMES.length);
  expect(all[0].href).toBe("https://github.com/roll-sh/roll/releases/download/desktop-v0.1.0/roll-0.1.0-mac-arm64.dmg");
  expect(parseRelease({ version: "../x", files: [] })).toBeNull();
});

it("the version picked is the one that downloads, and a release without it gives the nearest", () => {
  const name = (names: string[], ...pick: Parameters<typeof pickDownload> extends [unknown, ...infer R] ? R : never) => pickDownload(desktopDownloads(release(names)), ...pick)?.name;
  expect(name(NAMES, "linux", "x64", "arch")).toBe("roll-0.1.0-linux-x64.pacman");
  expect(name(NAMES, "linux", "arm64", "fedora")).toBe("roll-0.1.0-linux-aarch64.rpm");
  expect(name(NAMES, "mac", "x64", "arch")).toBe("roll-0.1.0-mac-x64.dmg");
  expect(name(NAMES, "mac", null, "any")).toBe("roll-0.1.0-mac-arm64.dmg");
  expect(name(NAMES.slice(0, 6), "linux", "arm64", "arch")).toBe("roll-0.1.0-linux-arm64.AppImage");
});

it("a visitor's computer is told from their browser, and a phone or an iPad isn't one", async () => {
  const mac = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15";
  expect(desktopOs(mac)).toBe("mac");
  expect(desktopOs(mac, 5)).toBeNull();
  expect(desktopOs("Mozilla/5.0 (Windows NT 10.0; Win64; x64)")).toBe("win");
  expect(desktopOs("Mozilla/5.0 (X11; Linux x86_64)")).toBe("linux");
  expect(desktopOs("Mozilla/5.0 (Linux; Android 16; Pixel 9)")).toBeNull();
  expect(linuxKind("Mozilla/5.0 (X11; Ubuntu; Linux x86_64; rv:148.0)")).toBe("debian");
  expect(linuxKind("Mozilla/5.0 (X11; Linux x86_64)")).toBe("any");
  expect(linuxDistro("Mozilla/5.0 (X11; Ubuntu; Linux x86_64; rv:148.0)")).toBe("ubuntu");
  expect(linuxDistro("Mozilla/5.0 (X11; Arch Linux; Linux x86_64)")).toBe("arch");
  expect(linuxDistro("Mozilla/5.0 (X11; Linux x86_64)")).toBeNull();
  // A Mac's "Intel" says nothing: only a browser that's asked knows.
  expect(await desktopChip({ userAgent: mac } as Navigator)).toBeNull();
  const asked = { userAgent: mac, userAgentData: { getHighEntropyValues: async () => ({ architecture: "arm" }) } };
  expect(await desktopChip(asked as unknown as Navigator)).toBe("arm64");
});
