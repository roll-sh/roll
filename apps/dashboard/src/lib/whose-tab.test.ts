// @vitest-environment jsdom
import { act, renderHook } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { SignInAnswer } from "./accounts-api";
import { acceptSignIn, signOut } from "./accounts-session";
import { useDraft } from "./drafts";
import { unfinished } from "./whose-tab";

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
