import { describe, expect, it } from "vitest";
import type { Finding, Sync } from "@/lib/secrets-api";
import { calledThere, failure, foundInSync, stateOf } from "./syncs";

const sync = (more: Partial<Sync>) => ({ id: "syn_1", environment: "production", path: "/", kind: "vercel", target: { project: "acme-shop", token_key: "VERCEL_TOKEN" }, status: "ok", ...more }) as Sync;

describe("what the server says of a sync, for a person", () => {
  // The texts are the ones rolld writes (rolld/src/secrets/syncs, roll-secrets/src/{syncs,clouds}.rs).
  it("names what stopped it and what helps", () => {
    const of = (error: string, more: Partial<Sync> = {}) => {
      const { says, fix } = failure(sync(more), error);
      return [says, fix];
    };
    expect(of("vercel acme-shop: listing: 403 Forbidden forbidden")).toEqual(["Vercel refused VERCEL_TOKEN", "token"]);
    expect(of("VERCEL_TOKEN isn't set in production:/")).toEqual(["VERCEL_TOKEN isn't set here", "token"]);
    expect(of("vercel acme-shop: 404 Not Found not_found")).toEqual(["Vercel has no acme-shop", "change"]);
    expect(of("vercel acme-shop: 503 Service Unavailable ")).toEqual(["Vercel didn't answer", "wait"]);
    expect(of("google-secret-manager shop-prod: the token request: 400 Bad Request invalid_grant", { kind: "google-secret-manager", target: { project: "shop-prod", service_account_key: "GCP_KEY" } })).toEqual(["Google Secret Manager refused GCP_KEY", "token"]);
    expect(of("sync@shop-prod.iam.gserviceaccount.com didn't give roll a token for this sync: 403 PERMISSION_DENIED (its trust names issuer i and subject s)", { kind: "google-secret-manager", target: { project: "shop-prod" } })).toEqual(["Google doesn't trust roll yet", "trust"]);
    expect(of("not synced: DATABASE_URL: a variable of that name exists in vercel acme-shop and roll didn't make it")).toEqual(["Vercel has a DATABASE_URL of its own", "change"]);
    expect(of("not synced: A: too long; B: too long")).toEqual(["2 names weren't sent", "change"]);
  });

  it("says a stop by a person and one by roll differently", () => {
    expect(stateOf(sync({ paused_at: 1 }))).toMatchObject({ is: "off", says: "is paused" });
    expect(stateOf(sync({ paused_at: 1, paused_why: "failing since 2026-12-01 10:00 UTC: vercel acme-shop: 401 Unauthorized ; an admin resumes it once it's fixed" }))).toMatchObject({ is: "bad", says: "stopped, Vercel refused VERCEL_TOKEN" });
  });

  it("reads Health's findings about one", () => {
    const f = { issue: "sync_stopped", key: "syn_1", detail: "netlify sync stopped: failing since 2026-12-01 10:00 UTC: netlify docs: 401 Unauthorized; an admin resumes it once it's fixed" } as Finding;
    expect(foundInSync([f])).toEqual({ name: "Netlify", says: "Stopped, its sign-in was refused" });
    expect(foundInSync([{ ...f, issue: "leaked", key: "A" }])).toBeUndefined();
  });

  it("names them there as the server does", () => {
    expect(calledThere(sync({ prefix: "SHOP_", template: "{{ENVIRONMENT}}_{{prefix}}{{key}}" }), "A")).toBe("PRODUCTION_SHOP_A");
  });
});
