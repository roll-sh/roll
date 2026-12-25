import { expect, it } from "vitest";
import { parseFirewall } from "@/lib/apps-api";
import { accessOf, network, peopleIn, ruleOf, waysOf, wrongIn } from "./access";

it("keeps everybody who gets in when one thing about them changes, and never says it's open while it isn't", () => {
  const env = { private: true, sso: { provider: "google" as const, allow: ["@acme.com"] }, callers: ["web/production"], password: true };
  expect(waysOf(env)).toEqual(["named", "password"]);
  expect(accessOf(env)).toEqual({ sso: env.sso, callers: env.callers });
  // The server only says that there's a gate: whatever else it is, it isn't open.
  expect(waysOf({ private: true })).toEqual(["link"]);
  expect(waysOf({ private: false })).toEqual(["anyone"]);
  // One that tells which secrets there are keeps them too, but for the one that's changed.
  const tells = { ...env, link: true, bypass: false };
  expect(waysOf(tells)).toEqual(["named", "password", "link"]);
  expect(accessOf(tells)).toEqual({ sso: env.sso, callers: env.callers, keep: ["token", "password"] });
  expect(accessOf(tells, "password")!.keep).toEqual(["token"]);
});

it("reads who may come in, and says what's wrong with a name nobody could sign in as", () => {
  expect(peopleIn("Ada@acme.com, @studio.example ada@acme.com", "google")).toEqual(["ada@acme.com", "@studio.example"]);
  expect(peopleIn("group:Site team@acme.com", "sso")).toEqual(["group:site team@acme.com"]);
  expect(peopleIn("org:acme", "github")).toEqual(["org:acme"]);
  for (const [text, by] of [["", "google"], ["ada", "google"], ["org:acme", "google"], ["group:design@acme.com", "github"], ["*@acme.com", "google"]] as const) expect(peopleIn(text, by), text).toBeTypeOf("string");
});

it("refuses a typed rule with a word nobody knows, which would turn away more than was meant", () => {
  // Read as it is, it would turn away everything under /api.
  expect(parseFirewall("deny /api/* metod=DELETE")).toEqual([{ action: "deny", path: "/api/*" }]);
  expect(wrongIn("deny /api/* metod=DELETE")).toMatch(/metod=DELETE/);
  for (const bad of ["block /x", "limit /login", "deny", "limit 10 key=header:x-key", "deny method="]) expect(wrongIn(bad), bad).toBeDefined();
  for (const good of ["deny /admin/*", "limit 10:20 /login method=POST", "deny header=x-bot:yes", "log ua=Bad Bot 1.0"]) expect(wrongIn(good), good).toBeUndefined();
  expect(["203.0.113.7", "203.0.113.0/24", "2001:db8::/32"].every(network)).toBe(true);
  expect(["999.1.1.1", "203.0.113.0/33", "office", "1.2.3", "::1/129"].some(network)).toBe(false);
});

it("says a rule in words", () => {
  expect(ruleOf({ action: "limit", path: "/login", methods: ["POST"], per_minute: 10, key: "header:x-key" })).toEqual({ does: "Slow down", path: "/login", whom: "POST requests, past 10 a minute for each header x-key" });
  expect(ruleOf({ action: "deny", ips: ["192.0.2.9/32"] }).whom).toBe("192.0.2.9");
});
