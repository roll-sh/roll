/**
 * The desktop app's newest release, read on the server from its feed on GitHub and kept between
 * pages, so a visit doesn't wait for GitHub and a GitHub that's out doesn't empty the page.
 */
import { createServerFn } from "@tanstack/react-start";
import { parseRelease, type DesktopRelease } from "./desktop-release";
import { GITHUB_REPO } from "./own-stars";

const FEED = `https://github.com/${GITHUB_REPO}/releases/download/desktop-latest/latest.json`;
const FRESH_MS = 5 * 60_000;
const RETRY_MS = 30_000;
const TIMEOUT_MS = 3_000;

let known: DesktopRelease | null = null;
let due = 0;
let reading: Promise<void> | undefined;

async function read(): Promise<DesktopRelease | null> {
  try {
    const res = await fetch(FEED, { signal: AbortSignal.timeout(TIMEOUT_MS) });
    return res.ok ? parseRelease(await res.json()) : null;
  } catch {
    return null;
  }
}

export const loadDesktopRelease = createServerFn({ method: "GET" }).handler(async (): Promise<DesktopRelease | null> => {
  if (!reading && Date.now() >= due) {
    reading = read().then((r) => {
      known = r ?? known;
      due = Date.now() + (r ? FRESH_MS : RETRY_MS);
      reading = undefined;
    });
  }
  if (!known) await reading;
  return known;
});
