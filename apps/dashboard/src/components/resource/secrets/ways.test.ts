import { expect, test } from "vitest";
import type { Identity } from "@/lib/secrets-api";
import { done, madeOf, signs, starts, summary } from "./signs";
import { find, ways, word, type At } from "./ways";

const api = "https://roll.example.com";
const at: At = { api, project: "my shop", env: "production", path: "/payments", key: "STRIPE_SECRET_KEY", install: "curl -fsSL https://roll.example.com/install.sh | sh", windows: "irm https://roll.example.com/install.ps1 | iex" };
const texts = (id: string, more: Partial<At> = {}) => ways.find((w) => w.id === id)!.steps({ ...at, ...more }).flatMap((s) => (typeof s.code === "string" ? s.code : (s.code ?? []).map(([, c]) => c)));

test("every way reads the environment and the folder that are picked, as a shell takes them", () => {
  for (const w of ways) {
    // It only says whether a push has one in it, wherever that's from.
    if (w.id === "hook") continue;
    const said = texts(w.id).join("\n");
    expect(said, w.id).toContain("production");
    expect(said, w.id).toContain("/payments");
    expect(said, w.id).not.toMatch(/undefined|\[object| my shop/);
  }
  expect(texts("terminal")[2]).toBe("roll secrets setup -p 'my shop' -e production --path /payments");
  expect(word("it's")).toBe("'it'\\''s'");
});

test("what signs in stands in the lines once it's let in", () => {
  const who = { id: "idn_7", kind: "oidc", issuer: "https://token.actions.githubusercontent.com", audience: api } as Identity;
  expect(texts("github").join()).toContain("idn_…");
  for (const line of texts("github", { who })) expect(line).toContain("idn_7");
});

test("letting something in asks the server for exactly that", () => {
  const { github, aws, machine, oidc, pod } = signs;
  const shop = { ...starts(github), repo: " acme/shop " };
  expect(madeOf(github, shop, api)).toEqual({ issuer: "https://token.actions.githubusercontent.com", audience: api, subject: "repo:acme/shop:*", claims: { ref: "refs/heads/main" } });
  expect(done(github, { ...shop, repo: "acme/*" })).toBe(false);
  expect(done(oidc, { ...starts(oidc), issuer: "https://ci.example.com", subject: "*" })).toBe(false);
  expect(madeOf(oidc, { ...starts(oidc), issuer: "https://ci.example.com", subject: "a", claims: "x=1=2\n" }, api)).toMatchObject({ claims: { x: "1=2" } });
  expect(done(pod, { ...starts(pod), issuer: "kubernetes.default.svc" })).toBe(false);
  expect(done(pod, { ...starts(pod), issuer: "kubernetes.default.svc", jwks: '{"keys":[{}]}' })).toBe(true);
  expect(madeOf(aws, { arn: "arn:aws:iam::123456789012:role/web" }, api)).toEqual({ kind: "aws", arn: "arn:aws:iam::123456789012:role/web" });
  expect(done(aws, { arn: "arn:aws:iam::123456789012:root" })).toBe(false);
  expect(madeOf(machine, { called: "racks" }, api)).toEqual({ kind: "machine" });
  expect(summary({ kind: "oidc", issuer: "https://token.actions.githubusercontent.com", subject: "repo:acme/shop:*", claims: { ref: "refs/heads/main" } })).toBe("acme/shop on main");
});

test("a way is found by what else it's called", () => {
  expect(find("k8s").map((w) => w.id)).toContain("kubernetes");
  expect(find("jenkins").map((w) => w.id)).toEqual(["ci"]);
});
