import { afterEach, describe, expect, it, vi } from "vitest";
import { accessApi } from "./access-api";
import { secretsApi } from "./secrets-api";
import { forgetSeqs } from "./secrets-seq";

/** Each request's `X-Roll-Min-Seq`, by path; each answer carries the next of `seqs` (and `region`). */
function serve(answers: { seq?: string; region?: boolean; body?: unknown; status?: number }[]) {
  const sent: { path: string; min: string | null }[] = [];
  const f = vi.fn(async (url: string, init?: RequestInit) => {
    const headers = new Headers(init?.headers);
    sent.push({ path: new URL(url).pathname, min: headers.get("x-roll-min-seq") });
    const a = answers.shift() ?? {};
    const h: Record<string, string> = {};
    if (a.seq) h["x-roll-seq"] = a.seq;
    if (a.region) h["x-roll-region"] = "us-west-2";
    return Response.json(a.body ?? [], { status: a.status ?? 200, headers: h });
  });
  vi.stubGlobal("fetch", f);
  return sent;
}

afterEach(() => {
  vi.unstubAllGlobals();
  forgetSeqs();
});

describe("read-your-writes across regions", () => {
  it("sends roll secrets the newest seq seen, a token's made outside it too, and lets only the home's answer move them back", async () => {
    const shop = secretsApi("prj_shop");
    const sent = serve([
      // A token made (roll-access, outside roll secrets): the beat after it.
      { seq: "141", status: 201, body: { grant: { id: "grt_1", rules: [] }, token: "rlt_not-a-real-token" } },
      // A read of the project sends it; a read region's answer at a newer seq moves it on.
      { seq: "145", region: true },
      { seq: "144", region: true },
      // The home's answer far behind: its beacon went back (a restore), for every project.
      { seq: "3" },
      {},
      { seq: "4", region: true },
      {},
    ]);
    await accessApi.create({ name: "ci", rules: [] } as never);
    await shop.environments();
    await shop.environments();
    await shop.environments();
    const blog = secretsApi("prj_blog");
    await blog.environments();
    await blog.environments();
    await blog.environments();
    expect(sent.map((s) => s.min)).toEqual([null, "141", "145", "145", "3", "3", "4"]);
    expect(sent[0].path).toBe("/v1/access/tokens");
  });
});
