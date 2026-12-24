import { createHash } from "node:crypto";
import { describe, expect, it, vi } from "vitest";
import { plainRules, siteCode, siteOf, siteRedirectOk } from "./consent";

describe("consent words and links", () => {
  it("says what rules allow, ask about and leave out", () => {
    const p = plainRules([{ product: "*", resources: "*", actions: { read: "allow", write: "allow", delete: "ask", deploy: "ask" } }]);
    expect(p.can).toHaveLength(2);
    expect(p.asks).toBe("Asks you before deleting things or shipping to production");
    expect(p.cant).toBe("Can't read secrets or manage people and tokens");
  });

  it("takes a site as people type it", () => {
    for (const [typed, is] of [
      ["northwind.dev", "https://northwind.dev"],
      [" https://Northwind.dev/ ", "https://northwind.dev"],
      ["localhost:3000", "http://localhost:3000"],
      ["http://northwind.dev", null],
      ["northwind", null],
      ["northwind.dev/pricing", null],
      ["", null],
    ] as const)
      expect(siteOf(typed), typed).toBe(is);
  });

  it("gives a site code that sends people off and takes them back", async () => {
    const js = siteCode({ site: "https://northwind.dev", scope: "agent", roll: "https://roll.test", api: "https://api.roll.test" }).replace("request: Request", "request");
    const { GET } = (await import(/* @vite-ignore */ `data:text/javascript,${encodeURIComponent(js)}`)) as { GET: (r: Request) => Promise<Response> };
    const out = await GET(new Request("https://northwind.dev/api/roll/connect"));
    const ask = new URL(out.headers.get("location")!);
    expect(ask.origin + ask.pathname).toBe("https://roll.test/oauth/authorize");
    expect(siteRedirectOk(ask.searchParams.get("client_id")!, ask.searchParams.get("redirect_uri")!)).toBe(true);
    const cookie = /roll=[^;]+/.exec(out.headers.get("set-cookie")!)![0];
    const back = (state: string) => {
      const r = new Request(`https://northwind.dev/api/roll/callback?code=c1&state=${state}`);
      return GET({ url: r.url, headers: { get: () => cookie } } as unknown as Request);
    };
    const token = vi.spyOn(globalThis, "fetch").mockImplementation(async () => Response.json({ access_token: "a", refresh_token: "r" }));
    expect((await back("someone-elses")).status).toBe(400);
    expect(token).not.toHaveBeenCalled();
    expect((await back(ask.searchParams.get("state")!)).status).toBe(302);
    const sent = token.mock.calls[0][1]!.body as URLSearchParams;
    const digest = createHash("sha256").update(sent.get("code_verifier")!).digest("base64url");
    expect([sent.get("client_id"), sent.get("code"), digest]).toEqual(["https://northwind.dev", "c1", ask.searchParams.get("code_challenge")]);
  });
});
