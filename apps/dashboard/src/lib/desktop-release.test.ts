import { expect, it } from "vitest";
import { desktopDownloads, desktopOs, parseRelease } from "./desktop-release";

it("a release's files become a download for each system, from that version's own release", () => {
  const names = ["mac-arm64.dmg", "mac-x64.dmg", "win-x64.exe", "win-arm64.exe", "linux-x86_64.AppImage", "linux-amd64.deb", "linux-arm64.AppImage", "linux-arm64.deb"];
  const release = parseRelease({ version: "0.1.0", files: names.map((n) => ({ name: `roll-0.1.0-${n}`, size: 1 })) });
  const all = desktopDownloads(release!);
  expect(all.map((d) => d.os)).toEqual(["mac", "mac", "win", "win", "linux", "linux", "linux", "linux"]);
  expect(all[0].href).toBe("https://github.com/roll-sh/roll/releases/download/desktop-v0.1.0/roll-0.1.0-mac-arm64.dmg");
  expect(parseRelease({ version: "../x", files: [] })).toBeNull();
});

it("a visitor's computer is told from their browser, and a phone or an iPad isn't one", () => {
  const mac = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15";
  expect(desktopOs(mac)).toBe("mac");
  expect(desktopOs(mac, 5)).toBeNull();
  expect(desktopOs("Mozilla/5.0 (Windows NT 10.0; Win64; x64)")).toBe("win");
  expect(desktopOs("Mozilla/5.0 (X11; Linux x86_64)")).toBe("linux");
  expect(desktopOs("Mozilla/5.0 (Linux; Android 16; Pixel 9)")).toBeNull();
});
