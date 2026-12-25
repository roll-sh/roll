import { useCallback, useContext, useLayoutEffect, useRef, useState } from "react";
import { copySecret } from "@/lib/clipboard";
import { subscribeToken } from "@/lib/code-token";
import { Looking, sameEyes } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";

/**
 * For what's shown only while somebody looks. The answer says whether they still do: an answer that
 * comes after they left isn't shown when they come back. `left` drops what was shown: when its page,
 * its place or its popup closes (a page is kept, hidden, so its state would be too), and on a sign-out.
 */
export function useHere(left: () => void): () => boolean {
  const look = useContext(Looking);
  const there = useRef(false);
  const drop = useRef(left);
  drop.current = left;
  useLayoutEffect(() => {
    there.current = true;
    const off = [look.subscribe(() => !look.now && drop.current()), subscribeToken(() => drop.current())];
    return () => {
      off.forEach((o) => o());
      there.current = false;
      drop.current();
    };
  }, [look]);
  return useCallback(() => there.current && look.now, [look]);
}

/** Whether an answer is still about what's on screen, where another branch can be chosen meanwhile: `is(the one it was asked for)`. */
export function useStill(now: string): (asked: string) => boolean {
  const latest = useRef(now);
  latest.current = now;
  return useCallback((asked) => latest.current === asked, []);
}

const nothing = () => {};
/**
 * Copies a password or a value that's asked for by the press, and says whether it did: not when they
 * left meanwhile, or chose another one (`of`). What they'd paste would be the one they no longer look at.
 * Where only the button went, as with its popup, that's said: they'd paste what was copied before. Not
 * "press Copy again": where another secret was chosen, the button that's there now is that one's.
 */
export function useCopies(of = ""): (value: Promise<string>) => Promise<boolean> {
  const look = useContext(Looking);
  const here = useHere(nothing);
  const still = useStill(of);
  return useCallback(
    async (value) => {
      const on = () => here() && still(of);
      const checked = value.then((v) => {
        if (!on()) throw new Error("They left");
        return v;
      });
      await copySecret(checked).catch((e) => {
        if (on()) throw e;
        if (look.now && still(of)) showNotice({ text: "Not copied.", error: true });
      });
      return on();
    },
    [look, here, still, of],
  );
}

/** What was made for somebody who had left: what it's called ("The key mailer"), and how it's deleted again. */
export type Late = { name: string; /** What happened to it, where it was there already. */ did?: string; /** What wasn't shown, where that isn't the thing itself: "its secret". */ unseen?: string; /** Where it works for a moment only: "It works for 10 minutes." */ works?: string; end?: () => Promise<unknown> };
/** Says that something works now that nobody has seen, and offers to delete it. */
export function madeUnseen(late: Late) {
  const { name, did = "was made", unseen = "it", works = "It works all the same.", end } = late;
  // It's still there when that fails: this comes back after what went wrong.
  const failed = (e: unknown) => (madeUnseen(late), noticeFailed(`${name} wasn't deleted`, e));
  const done = () => showNotice({ text: `${name} is deleted` });
  const run = () => {
    const same = sameEyes();
    void end!().then(() => same() && done(), (e) => same() && failed(e));
  };
  showNotice({ text: `${name} ${did} after you left, so ${unseen} was never shown. ${works}`, error: true, stays: true, action: end && { label: "Delete it", run } });
}

/**
 * A key, a password or a link that was just made and is shown once: in this part only, gone when it's
 * left, and never there when somebody comes back. When it's made after they left, that's said: with
 * `late` it's named and can be deleted, and `what` is for one that can't, as a new password.
 */
export function useShownOnce<T extends object | string>(what: string) {
  const [made, set] = useState<T>();
  const here = useHere(() => set(undefined));
  /** Whether it's still for whoever pressed. */
  const same = useRef(sameEyes());
  useLayoutEffect(() => void (same.current = sameEyes()));
  const show = useCallback(
    (now: T | undefined | ((was: T | undefined) => T | undefined), late?: Late) => {
      if (now === undefined || here()) return set(now);
      if (!same.current()) return;
      if (late) return madeUnseen(late);
      // Without either there's nothing to change any more.
      if (typeof now !== "function") showNotice({ text: `You left before ${what} was shown, and it isn't shown again. Make a new one.`, error: true, stays: true });
    },
    [here, what],
  );
  return [made, show] as const;
}

/** Beside something that's shown once and is held further up: it's dropped there when this is left. `drop` takes only its own away, as another may have been made since. */
export function GoneWith({ drop }: { drop: () => void }) {
  useHere(drop);
  return null;
}
