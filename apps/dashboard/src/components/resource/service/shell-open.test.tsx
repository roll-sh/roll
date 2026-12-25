import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { acceptSignIn, signOut } from "@/lib/accounts-session";
import type { SignInAnswer } from "@/lib/accounts-api";
import { lookAt, openShell, useShell, type Way } from "./shell-open";

afterEach(() => vi.unstubAllGlobals());

it("keeps a shell from whoever is in this tab next, and not from the same person signing in again", async () => {
  vi.stubGlobal("fetch", async () => new Response(JSON.stringify({ id: "sh_1" }), { status: 201 }));
  const signIn = (handle: string) => act(async () => acceptSignIn({ status: "signed_in", csrf: "c", user: { id: `usr_${handle}`, handle } } as unknown as SignInAnswer));
  const { result } = renderHook(() => useShell("svc_web", "production"));
  await signIn("ada");
  await act(() => openShell("svc_web", "production", { id: "", name: "The app", says: "", at: "The app", body: {} } as Way, {}));
  await signIn("ada");
  expect(result.current?.id).toBe("sh_1");
  await act(signOut);
  await waitFor(() => expect(result.current).toBeUndefined());
});

it("closes when its page is left, and not when it's only drawn again", async () => {
  const asked: string[] = [];
  vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => (asked.push(`${init?.method ?? "GET"} ${new URL(url, "http://roll").pathname}`), init?.method === "DELETE" ? new Response(null, { status: 204 }) : new Response(JSON.stringify({ id: "sh_2" }), { status: 201 })));
  const { result } = renderHook(() => useShell("svc_web", "production"));
  await act(() => openShell("svc_web", "production", { id: "", name: "The app", says: "", at: "The app", body: {} } as Way, {}));
  const wait = () => act(() => new Promise((done) => setTimeout(done, 350)));
  const left = lookAt(result.current!);
  left();
  const leftAgain = lookAt(result.current!);
  await wait();
  expect(result.current?.id).toBe("sh_2");
  leftAgain();
  await wait();
  expect(result.current).toBeUndefined();
  expect(asked.filter((a) => a.startsWith("DELETE"))).toEqual(["DELETE /v1/apps/services/svc_web/environments/production/shell/sessions/sh_2"]);
});
