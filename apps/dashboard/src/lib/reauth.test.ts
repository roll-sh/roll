import { afterEach, describe, expect, it, vi } from "vitest";
import { onReauthRequired, withReauth } from "./reauth";
import { ApiError, call } from "./roll-api";
import { req } from "./secrets-call";

describe("sudo mode on a product's API", () => {
  afterEach(() => {
    onReauthRequired(null);
    vi.unstubAllGlobals();
  });
  it("a token made from a session confirms, then is made", async () => {
    const f = vi.fn();
    f.mockResolvedValueOnce(new Response(JSON.stringify({ error: "confirm it's you first", code: "reauth_required" }), { status: 403 }));
    f.mockResolvedValueOnce(new Response(JSON.stringify({ grant: { id: "grt_1" }, token: "rlt_x" }), { status: 201 }));
    vi.stubGlobal("fetch", f);
    const confirm = vi.fn(async () => {});
    onReauthRequired(confirm);
    await expect(call("POST", "/v1/access/tokens", { name: "ci" })).resolves.toMatchObject({ grant: { id: "grt_1" } });
    expect(f).toHaveBeenCalledTimes(2);
    expect(confirm).toHaveBeenCalledOnce();
  });
  it("a protected environment's step-up confirms, then reveals", async () => {
    const f = vi.fn();
    f.mockResolvedValueOnce(new Response(JSON.stringify({ error: "confirm it's you first", code: "step_up_required" }), { status: 403 }));
    f.mockResolvedValueOnce(new Response(JSON.stringify({ values: { A: "1" } }), { status: 200 }));
    vi.stubGlobal("fetch", f);
    const confirm = vi.fn(async () => {});
    onReauthRequired(confirm);
    await expect(req("GET", "/v1/secrets/projects/prj_a/environments/production/values")).resolves.toMatchObject({ values: { A: "1" } });
    expect(f).toHaveBeenCalledTimes(2);
    expect(confirm).toHaveBeenCalledWith("step_up_required", undefined);
  });
  it("calls refused together wait for one confirmation, and both go on", async () => {
    const refused = Object.assign(new Error("confirm"), { code: "step_up_required" });
    let done = () => {};
    const confirm = vi.fn(() => new Promise<void>((r) => (done = r)));
    onReauthRequired(confirm);
    const both = Promise.all(["a", "b"].map((v) => withReauth(vi.fn().mockRejectedValueOnce(refused).mockResolvedValueOnce(v))));
    await vi.waitFor(() => expect(confirm).toHaveBeenCalled());
    await Promise.resolve();
    done();
    await expect(both).resolves.toEqual(["a", "b"]);
    expect(confirm).toHaveBeenCalledOnce();
  });
  it("any other refusal is the caller's, with its code", async () => {
    vi.stubGlobal("fetch", vi.fn().mockResolvedValueOnce(new Response(JSON.stringify({ error: "no", code: "forbidden" }), { status: 403 })));
    onReauthRequired(vi.fn(async () => {}));
    const e = await call("POST", "/v1/access/tokens", {}).catch((x) => x);
    expect(e).toBeInstanceOf(ApiError);
    expect((e as ApiError).code).toBe("forbidden");
  });
});
