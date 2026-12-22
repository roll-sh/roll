/**
 * roll's star counts, read on the server: the browser's policy (start.ts) doesn't let a page call
 * GitHub, and GitHub answers an address without a login only 60 times an hour, so each server asks
 * once per `FRESH_MS` for everyone.
 */

import { createServerFn } from "@tanstack/react-start";
import { GITHUB_REPO, ROLL_REPO, type OwnStars } from "./own-stars";
import { serverApi } from "./roll-api";

const FRESH_MS = 15 * 60_000;
/** How long until a failed read is tried again. */
const RETRY_MS = 60_000;
/** The longest the first page after a start waits for a count. */
const TIMEOUT_MS = 1_000;

async function read(url: string, field: string): Promise<number | null> {
  try {
    const res = await fetch(url, { signal: AbortSignal.timeout(TIMEOUT_MS) });
    if (!res.ok) return null;
    const n = ((await res.json()) as Record<string, unknown>)[field];
    return typeof n === "number" ? n : null;
  } catch {
    return null;
  }
}

/**
 * The count `field` of the repo at `url`, kept between pages. Only the first read is waited for;
 * after it a page takes the last count at once while an old one is read again behind it, and a
 * failed read keeps the last count.
 */
export function starCounter(url: () => string, field: string) {
  let count: number | null = null;
  let due = 0;
  let settled = false;
  let reading: Promise<void> | undefined;
  return async () => {
    if (!reading && Date.now() >= due) {
      reading = read(url(), field).then((n) => {
        count = n ?? count;
        due = Date.now() + (n === null ? RETRY_MS : FRESH_MS);
        settled = true;
        reading = undefined;
      });
    }
    if (!settled) await reading;
    return count;
  };
}

const github = starCounter(() => `https://api.github.com/repos/${GITHUB_REPO}`, "stargazers_count");
const roll = starCounter(() => `${serverApi()}/v1/code/repos/${ROLL_REPO}`, "stars_count");

export const loadOwnStars = createServerFn({ method: "GET" }).handler(async (): Promise<OwnStars> => {
  const [r, g] = await Promise.all([roll(), github()]);
  return { roll: r, github: g };
});
