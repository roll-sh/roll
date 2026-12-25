import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

/** A window with localStorage and events, enough for code-token. */
function fakeWindow() {
  const store = new Map<string, string>();
  const target = new EventTarget();
  return Object.assign(target, {
    localStorage: {
      getItem: (k: string) => store.get(k) ?? null,
      setItem: (k: string, v: string) => void store.set(k, v),
      removeItem: (k: string) => void store.delete(k),
    },
  });
}

beforeEach(() => vi.stubGlobal("window", fakeWindow()));
afterEach(() => {
  vi.unstubAllGlobals();
  vi.resetModules();
});

describe("code token", () => {
  it("sends the session cookie on every request and the session's CSRF token only on writes", async () => {
    const { setCsrf, withSession } = await import("./code-token");
    expect(withSession({ method: "POST" })).toEqual({ method: "POST", headers: undefined, credentials: "include" });
    setCsrf("c1");
    expect(withSession({ headers: { a: "1" } })).toEqual({ headers: { a: "1" }, credentials: "include" });
    expect(withSession({ method: "delete", headers: { a: "1" } })).toEqual({ method: "delete", headers: { a: "1", "x-roll-csrf": "c1" }, credentials: "include" });
    setCsrf(null);
    expect(withSession({ method: "PATCH" }).headers).toBeUndefined();
  });

  /** A page that writes as it opens (a team preview's visit, reached by a redirect) waits for the
   *  session's first answer, so its write carries the CSRF token; reads never wait. */
  it("holds a page's first write until the session's CSRF token is known", async () => {
    const t = await import("./code-token");
    let answer!: () => void;
    const load = vi.fn(() => new Promise<void>((r) => (answer = () => (t.setCsrf("c9"), r()))));
    t.setSessionLoader(load);
    await t.readyToWrite("GET");
    expect(load).not.toHaveBeenCalled();
    const write = t.readyToWrite("POST").then(() => t.withSession({ method: "POST" }).headers);
    answer();
    expect(await write).toEqual({ "x-roll-csrf": "c9" });
    await t.readyToWrite("POST");
    expect(load).toHaveBeenCalledTimes(1);
  });

  it("stores, trims and clears the token, telling subscribers", async () => {
    const t = await import("./code-token");
    const changed = vi.fn();
    const off = t.subscribeToken(changed);
    expect(t.getToken()).toBeUndefined();
    t.setToken("  rlc_abc ");
    expect(t.getToken()).toBe("rlc_abc");
    t.setToken("");
    expect(t.getToken()).toBeUndefined();
    t.setToken("rlc_x");
    t.setToken(null);
    expect(t.getToken()).toBeUndefined();
    expect(changed).toHaveBeenCalledTimes(4);
    off();
    t.setToken("rlc_y");
    expect(changed).toHaveBeenCalledTimes(4);
  });

  it("follows other tabs through storage events for its key only", async () => {
    const t = await import("./code-token");
    const changed = vi.fn();
    t.subscribeToken(changed);
    const storage = (key: string | null) => Object.assign(new Event("storage"), { key });
    window.dispatchEvent(storage("roll.code.token"));
    window.dispatchEvent(storage("something.else"));
    window.dispatchEvent(storage(null));
    expect(changed).toHaveBeenCalledTimes(2);
  });

  it("sends the token to the products' APIs only while it's the operator's", async () => {
    const t = await import("./code-token");
    t.setToken("rlc_owner");
    expect(t.operatorHeaders()).toEqual({});
    t.setToken("operator-token", true);
    expect(t.operatorHeaders()).toEqual({ authorization: "Bearer operator-token" });
    t.markOperator(false);
    expect(t.operatorHeaders()).toEqual({});
    t.setToken("operator-token", true);
    t.setToken(null);
    expect(t.operatorHeaders()).toEqual({});
  });

  it("sends a 401 to sign-in only when nobody is signed in, and a person's sign-in drops the operator token", async () => {
    const assign = vi.fn();
    Object.assign(window, { location: { pathname: "/dashboard/projects", search: "?x=1", assign } });
    const t = await import("./code-token");
    // A signed-in admin's background call refused (a list that isn't theirs): they stay where they are.
    t.setSignedInCheck(async () => true);
    t.requestSignIn();
    await new Promise((r) => setTimeout(r, 0));
    expect(assign).not.toHaveBeenCalled();
    t.setSignedInCheck(async () => false);
    t.requestSignIn();
    await new Promise((r) => setTimeout(r, 0));
    expect(assign).toHaveBeenCalledWith("/signin?return_to=%2Fdashboard%2Fprojects%3Fx%3D1");

    t.setToken("rlc_owner");
    t.forgetOperatorToken();
    expect(t.getToken()).toBe("rlc_owner");
    t.setToken("operator-token", true);
    t.forgetOperatorToken();
    expect(t.getToken()).toBeUndefined();
    expect(t.operatorHeaders()).toEqual({});
  });
});
