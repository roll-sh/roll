// @vitest-environment jsdom
import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { SignInAnswer } from "./accounts-api";
import { acceptSignIn, signOut } from "./accounts-session";
import { useDraft } from "./drafts";
import { useNotice } from "./notice";
import { signOutHere } from "@/components/sign-out-here";
import { isLeaving, unfinished } from "./whose-tab";

afterEach(() => vi.unstubAllGlobals());

const signIn = (handle: string) => acceptSignIn({ status: "signed_in", csrf: "c", user: { id: `usr_${handle}`, handle } } as unknown as SignInAnswer);
/** The page goes, for the one that's loaded anew. */
const pageGoes = () => window.dispatchEvent(new Event("pagehide"));
const typed = () => {
  const { result, unmount } = renderHook(() => useDraft("variables:svc_1:production:pasted", () => ""));
  unmount();
  return result.current[0];
};
const type = (text: string) => {
  const { result, unmount } = renderHook(() => useDraft("variables:svc_1:production:pasted", () => ""));
  act(() => result.current[1](text));
  unmount();
};

it("keeps what was typed for the same person, until they sign out or somebody else signs in", async () => {
  vi.stubGlobal("fetch", async () => new Response(null, { status: 204 }));
  expect(signIn("ada")).toBe(false);
  type("COLOR=blue");
  expect(signIn("ada")).toBe(false);
  expect(typed()).toBe("COLOR=blue");
  // The page they leave behind would ask first, and somebody else isn't asked.
  window.addEventListener("beforeunload", (e) => e.preventDefault());
  expect(unfinished()).toBe(true);
  expect(signIn("bea")).toBe(true);
  expect(unfinished()).toBe(false);
  expect(typed()).toBe("");
  pageGoes();
  type("COLOR=green");
  await signOut();
  expect(typed()).toBe("");
});

it("says so and keeps everything where roll can't be reached, and signs out so that closing the tab doesn't stop it", async () => {
  signIn("ada");
  pageGoes(); // The one that was somebody else's.
  signIn("ada");
  type("COLOR=blue");
  let settle: { ok: (r: Response) => void; no: (e: Error) => void };
  const sent = vi.fn((_url: string, _init?: RequestInit) => new Promise<Response>((ok, no) => (settle = { ok, no })));
  vi.stubGlobal("fetch", sent);
  vi.stubGlobal("alert", vi.fn());
  vi.stubGlobal("confirm", () => true);
  const { result } = renderHook(() => useNotice()?.text);
  const press = () => {
    let gone!: Promise<boolean>;
    act(() => void (gone = signOutHere("/signin")));
    return gone;
  };
  const first = press();
  expect(result.current).toBe("Signing out…");
  expect(await press()).toBe(false); // Pressed twice: asked once.
  expect(sent.mock.calls).toEqual([[expect.stringMatching(/\/v1\/accounts\/signout$/), expect.objectContaining({ method: "POST", keepalive: true })]]);
  await act(async () => (settle.no(new TypeError("Failed to fetch")), void expect(await first).toBe(false)));
  expect(window.alert).toHaveBeenCalledWith("Couldn't sign you out: roll can't be reached. You may still be signed in.");
  expect([result.current, typed(), isLeaving()]).toEqual([undefined, "COLOR=blue", false]);
  /** Roll's answer to the `nth` request. */
  const answer = async (nth: number, status: number, body?: unknown) => {
    await waitFor(() => expect(sent).toHaveBeenCalledTimes(nth));
    await act(async () => settle.ok(new Response(body ? JSON.stringify(body) : null, { status })));
  };
  const session = (handle: string) => ({ status: "signed_in", csrf: "another", user: { id: `usr_${handle}`, handle } });
  // Signed in anew in another tab, so this one's token is an old one. Somebody else there stays signed in.
  const theirs = press();
  await answer(2, 403, { error: "no", code: "csrf" });
  await answer(3, 200, session("bea"));
  expect([await theirs, sent.mock.calls.length, typed()]).toEqual([false, 3, "COLOR=blue"]);
  const again = press();
  await answer(4, 403, { error: "no", code: "csrf" });
  await answer(5, 200, session("ada"));
  await answer(6, 204);
  expect(await again).toBe(true);
  expect(sent.mock.calls[5]).toEqual([expect.stringMatching(/\/signout$/), expect.objectContaining({ headers: { "x-roll-csrf": "another" }, keepalive: true })]);
  expect([result.current, typed(), isLeaving()]).toEqual(["Signing out…", "", true]);
});

it("takes the operator's token out of the browser and ends the session beside it, also when roll is reached only the second time", async () => {
  vi.resetModules(); // A tab where nobody has signed in.
  const [here, { operatorHeaders, setToken }] = await Promise.all([import("@/components/sign-out-here"), import("./code-token")]);
  setToken("the-operators", true);
  const roll = { reached: false, session: true };
  vi.stubGlobal("fetch", async (_url: string, init: RequestInit) => {
    if (!roll.reached) throw new TypeError("Failed to fetch");
    const sent = new Headers(init.headers);
    // By a token alone, roll doesn't look at the session.
    if (init.method === "GET") return Response.json(sent.has("authorization") ? { status: "anonymous" } : { status: "signed_in", csrf: "its-own", user: { id: "usr_ada" } });
    if (sent.get("x-roll-csrf") !== "its-own") return Response.json({ error: "no", code: "csrf" }, { status: 403 });
    roll.session = false;
    return new Response(null, { status: 204 });
  });
  vi.stubGlobal("alert", vi.fn());
  vi.stubGlobal("confirm", () => true);
  expect(await here.signOutHere("/signin")).toBe(false);
  expect(window.alert).toHaveBeenCalledWith("Couldn't sign you out: roll can't be reached. The operator's token is out of this browser, but you may still be signed in.");
  expect([roll.session, operatorHeaders()]).toEqual([true, {}]);
  roll.reached = true;
  expect(await here.signOutHere("/signin")).toBe(true);
  expect(roll.session).toBe(false);
});

/** Whatever its name: a page that keeps something new needs no line anywhere for it. */
it("puts what the browser keeps aside with its person, and drops what signs them in", () => {
  signIn("ada");
  pageGoes();
  localStorage.setItem("roll.a-new-place", "Ada's");
  localStorage.setItem("roll.storage.session", "{}");
  sessionStorage.setItem("roll.a-new-place", "Ada's");
  sessionStorage.setItem("roll.invite-link", "{}");
  signIn("bea");
  pageGoes();
  expect([localStorage.getItem("roll.a-new-place"), sessionStorage.getItem("roll.a-new-place"), sessionStorage.getItem("roll.invite-link")]).toEqual([null, null, "{}"]);
  localStorage.setItem("roll.a-new-place", "Bea's");
  signIn("ada");
  pageGoes();
  expect([localStorage.getItem("roll.a-new-place"), localStorage.getItem("roll.storage.session")]).toEqual(["Ada's", null]);
});

it("doesn't load anew for ever where a name can't be changed", async () => {
  const page = async () => (vi.resetModules(), (await import("./whose-tab")).arrives("usr_ada"));
  localStorage.setItem("roll.person", "usr_bea");
  expect(await page()).toBe(true);
  const full = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw new DOMException("full", "QuotaExceededError");
  });
  expect(await page()).toBe(false);
  full.mockRestore();
});
