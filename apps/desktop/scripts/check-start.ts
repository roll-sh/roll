// Starts a packaged app and fails unless it opens its window and can look for updates. What a package
// lacks shows nowhere else: 0.1.0 was built, signed and approved by Apple, and opened nothing.
// It gets a profile and a page of its own, and no agent daemon.
// Run: node scripts/check-start.ts <the packaged app's executable>
import { spawn } from "node:child_process";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const WAIT_MS = 90_000;

const exe = resolve(process.argv[2] ?? "");
const profile = mkdtempSync(join(tmpdir(), "roll-start-"));

let shown = false;
const server = createServer((req, res) => {
  if (req.url === "/shown") shown = true;
  if (req.url?.startsWith("/feed/")) return void res.end("version: 0.0.1\nfiles:\n  - url: none\n    sha512: none\n");
  res.setHeader("content-type", "text/html");
  res.end("<!doctype html><title>roll</title><script>fetch('/shown')</script>");
});
await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
const at = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
writeFileSync(join(profile, "settings.json"), JSON.stringify({ url: `${at}/dashboard`, daemon: false, autoUpdate: { url: `${at}/feed` } }));

const app = spawn(exe, [], {
  // On Linux only an AppImage updates itself; it finds its own file here.
  env: { ...process.env, ROLL_DESKTOP_DATA: profile, ...(process.platform === "linux" ? { APPIMAGE: exe } : {}) },
  stdio: "inherit",
});
let ended: string | null = null;
app.on("error", (e) => (ended = e.message));
app.on("exit", (code, signal) => (ended = `it ended (${signal ?? code})`));

const log = () => {
  try {
    return readFileSync(join(profile, "logs", "desktop.log"), "utf8");
  } catch {
    return "";
  }
};
const missing = () => [!shown && "its window showed no page", !/is not available/.test(log()) && "it didn't look for an update"].filter(Boolean);

const until = Date.now() + WAIT_MS;
while (missing().length && !ended && Date.now() < until) await new Promise((r) => setTimeout(r, 250));

const wrong = [ended, ...missing()].filter(Boolean);
console.log(log());
console.log(wrong.length ? `::error::${exe}: ${wrong.join(", ")}` : `${exe} opens, and looks for updates`);
app.kill();
process.exit(wrong.length ? 1 : 0);
