/**
 * A page doesn't wait for good because one request does: a read that isn't answered in 15 seconds is given
 * up, with its connection (a browser has few), and says so. What a page hears (lib/known.ts) goes through
 * `inTime`, and each product's client sends its request through `forRead`, which knows the read it's for.
 *
 * Reads only. A change, a stream, an upload and a query somebody runs are never ended from here.
 */
const LIMIT = 15_000;
/** What asked in time and still isn't done, as a list of many pages, a query, or a check of a whole log. */
const MOST = 60_000;

export class Unanswered extends Error {
  constructor(ms: number) {
    super(`It didn't answer in ${ms / 1000} seconds.`);
  }
}

/**
 * What was sent got no answer: the server may have done it or not. A change like that is never offered again
 * as one that failed, which would do it twice. The page looks at what's there instead (`lookAgain`).
 */
export class NoAnswer extends Error {
  /** It changes nothing, so there's nothing to look for. */
  readonly reads: boolean;
  constructor(reads = false) {
    super("The answer didn't come back." + (reads ? "" : " It may have gone through."));
    this.reads = reads;
  }
}
/** For what a client sends as a change and `reads` says isn't one, as SQL that only reads. */
export const unheard = (e: unknown, reads: boolean) => (reads && e instanceof NoAnswer ? new NoAnswer(true) : e);
function lost(e: unknown) {
  // As fetch says it, in every browser.
  if (e instanceof TypeError) return true;
  if (!(e instanceof Error) || !("status" in e)) return false;
  // What stands in front of roll gave up on it. roll's own answer says what went wrong.
  return (e.status === 502 || e.status === 504) && /^(50[24]\b|<)/.test(e.message);
}

/**
 * For something that was to be made and whose answer was lost: it's looked for in its list, asked again
 * until somebody answers, so nobody makes a second one.
 */
export async function madeAnyway<T>(e: unknown, list: () => Promise<readonly T[]>, is: (one: T) => boolean): Promise<T> {
  if (!(e instanceof NoAnswer)) throw e;
  const made = (await listed(list)).find(is);
  if (made) return made;
  throw new Error("It wasn't made: roll didn't answer.");
}
/** A list as soon as somebody answers, for two minutes. */
export async function listed<T>(list: () => Promise<readonly T[]>): Promise<readonly T[]> {
  for (let tries = 1; ; tries++) {
    try {
      return await list();
    } catch {
      if (tries === 40) throw new Error("roll doesn't answer, so it isn't known yet whether it was made.");
    }
    await new Promise((f) => setTimeout(f, 3000));
  }
}

/** Everything on screen, each a way to ask for it again (lib/known.ts). */
export const looks = new Set<() => void>();
export const lookAgain = () => looks.forEach((look) => look());

type Read = { stop: AbortController; long: boolean; /** Requests it sent before it waited for anything. */ sent: number; open: number };
/** The read that's starting right now. */
let starting: Read | undefined;

/** Runs a read, and gives it up when nothing answers. `long`: it takes its time by nature. */
export function inTime<T>(run: () => Promise<T>, long = false): Promise<T> {
  const outer = starting;
  const mine: Read = { stop: new AbortController(), long: long || !!outer?.long, sent: 0, open: 0 };
  const answer = new Promise<T>((done, fail) => {
    const giveUp = (ms: number) => {
      const why = new Unanswered(ms);
      fail(why);
      mine.stop.abort(why);
    };
    let timer = setTimeout(() => {
      // It was answered, and goes on with what it heard.
      if (mine.long || (mine.sent && !mine.open)) timer = setTimeout(giveUp, MOST - LIMIT, MOST);
      else giveUp(LIMIT);
    }, LIMIT);
    const end = () => clearTimeout(timer);
    starting = mine;
    try {
      run().then(done, (e) => fail(unheard(e, true))).finally(end);
    } catch (e) {
      end();
      fail(e);
    } finally {
      starting = outer;
    }
  });
  return outer ? part(outer, answer) : answer;
}

function part<T>(of: Read, answer: Promise<T>): Promise<T> {
  of.sent++;
  of.open++;
  const end = () => void of.open--;
  answer.then(end, end);
  return answer;
}

/**
 * A client's request, sent as part of the read that asks for it: call it before anything is awaited. A change
 * has no limit, and says so when its answer is lost.
 */
export function forRead<T>(method: string, send: (signal?: AbortSignal) => Promise<T>): Promise<T> {
  const mine = starting;
  if (!mine) return method === "GET" ? send() : change(send);
  if (method === "GET") return part(mine, send(mine.stop.signal));
  // SQL has the server's own limit.
  mine.long = true;
  return send();
}
async function change<T>(send: () => Promise<T>): Promise<T> {
  // Without a connection nothing was sent.
  const off = typeof navigator !== "undefined" && navigator.onLine === false;
  try {
    return await send();
  } catch (e) {
    if (off || !lost(e)) throw e;
    // Once whoever sent it has put back what was shown.
    setTimeout(lookAgain);
    throw new NoAnswer();
  }
}
