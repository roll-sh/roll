/**
 * Who is looking at a public page (an owner's, a repository's): nobody, or someone signed in by
 * their session or a saved token, and what roll code says they are (`GET /v1/code`'s caller). The
 * pages render for everyone on the server; once the browser knows the viewer, their actions appear
 * in the same pages (repo settings, landing, reviews, the owner's settings). The API decides every
 * one of them again: this only chooses what to show.
 */

import { useRouter } from "@tanstack/react-router";
import { useEffect, useState, useSyncExternalStore } from "react";
import { useSession } from "./accounts-session";
import type { User } from "./accounts-api";
import type { CodeInfo, Repo } from "./code-api";
import { codeCall } from "./code-call";
import { getToken, subscribeToken } from "./code-token";
import { drawnSignedIn } from "./public-pages";
import { canWrite, isAdmin } from "./code-perms";
import { ROLL_API } from "./roll-api";
import { hintIn } from "./signed-in-hint";

export type Viewer =
  | { status: "anonymous" }
  /** The hint or a token says someone's here; the API hasn't said who yet. */
  | { status: "checking" }
  | {
      status: "signed_in";
      user: User | null;
      /** Their own owner (a person's handle, or a token's owner); null for the operator's token. */
      handle: string | null;
      admin: boolean;
      /** roll code's answer; null until it comes (or when it can't be had). */
      info: CodeInfo | null;
    };

// ── roll code's view of the viewer, asked once per who ──

let info: CodeInfo | null | undefined;
let asking: Promise<void> | null = null;
let generation = 0;
const listeners = new Set<() => void>();
const notify = () => listeners.forEach((l) => l());

// Quiet: a token that stopped working reads as nobody here, never a sign-in prompt on a public page.
const { call } = codeCall(ROLL_API, getToken);

function askInfo() {
  if (info !== undefined || asking) return;
  const mine = generation;
  asking = call<CodeInfo>("GET", "/v1/code")
    .then(
      (i) => {
        if (mine === generation) info = i;
      },
      () => {
        if (mine === generation) info = null;
      },
    )
    .finally(() => {
      if (mine === generation) asking = null;
      notify();
    });
}

let watching = false;
function subscribe(l: () => void) {
  listeners.add(l);
  if (!watching && typeof window !== "undefined") {
    watching = true;
    // Someone else now: forget what roll code said about the last one.
    subscribeToken(() => {
      generation++;
      info = undefined;
      asking = null;
      notify();
    });
  }
  return () => listeners.delete(l);
}

const noop = () => () => {};

/** The viewer, kept current: sign-in and sign-out here or in another tab show at once. */
export function useViewer(): Viewer {
  const session = useSession();
  const token = useSyncExternalStore(subscribeToken, () => getToken() ?? null, () => null);
  // On the server and while hydrating, the request's hint; then this browser's cookie.
  const hinted = useSyncExternalStore(noop, () => hintIn(document.cookie), drawnSignedIn);
  const known = useSyncExternalStore(subscribe, () => info, () => undefined);
  const someone = session.status === "signed_in" || Boolean(token);
  useEffect(() => {
    if (someone) askInfo();
  }, [someone, known]);

  if (someone) {
    const user = session.status === "signed_in" ? session.user : null;
    const i = known ?? null;
    const caller = i?.auth.caller;
    return {
      status: "signed_in",
      user,
      handle: user?.handle ?? (caller?.kind === "owner" ? caller.owner : null),
      admin: Boolean(user?.admin) || caller?.kind === "admin",
      info: i,
    };
  }
  if (session.status === "loading" && hinted) return { status: "checking" };
  return { status: "anonymous" };
}

// The first page a browser shows was read on the server, which reads as nobody (the session's
// cookie is the API's, not the site's). Every page after it is read in the browser, as the viewer.
let readOnServer = true;

/**
 * On the first page, once the viewer turns out to be signed in, read the page again as them (a
 * private repo, an owner's private repositories, a 404 that was only private). True while that
 * read, or the wait to know who's here, is going on.
 */
export function useReadAgainAsViewer(): boolean {
  const viewer = useViewer();
  const router = useRouter();
  const [again, setAgain] = useState(false);
  useEffect(() => {
    if (!readOnServer || viewer.status !== "signed_in") return;
    readOnServer = false;
    setAgain(true);
    void router.invalidate().finally(() => setAgain(false));
  }, [viewer.status, router]);
  // On to another page: its loader runs in the browser.
  useEffect(
    () =>
      router.subscribe("onResolved", (e) => {
        if (e.pathChanged) readOnServer = false;
      }),
    [router],
  );
  return (readOnServer && viewer.status === "checking") || again;
}

/** Whether the viewer may change this repo (its settings, landing, the queue). */
export function canChange(v: Viewer, repo: Pick<Repo, "owner">): boolean {
  return v.status === "signed_in" && !!v.info && canWrite(v.info, repo);
}

/** Whether the viewer is roll's operator or an admin (open mode counts, as the server does). */
export function isViewerAdmin(v: Viewer): boolean {
  return v.status === "signed_in" && (v.admin || (!!v.info && isAdmin(v.info)));
}
