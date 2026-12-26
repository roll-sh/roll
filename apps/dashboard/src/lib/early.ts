/** Code that's loaded before anybody asks for it: what's opened most goes first, so the two don't share a slow line. */
let first: Promise<unknown> = Promise.resolve();

/** The browser is told to save data: code only comes when it's asked for then. */
export const savesData = () => !!(navigator as Navigator & { connection?: { saveData?: boolean } }).connection?.saveData;

/** What's opened most from here. */
export function loadFirst(load: () => Promise<unknown> | undefined) {
  if (!savesData()) first = Promise.resolve(load()).catch(() => {});
}

/** The rest, once that is here (or didn't come). */
export function loadThen(load: () => Promise<unknown>) {
  if (!savesData()) void first.then(load).catch(() => {});
}
