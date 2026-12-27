import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import type { Approval, FactorProof } from "@/lib/access-api";
import { ApiError } from "@/lib/roll-api";
import { Approvals } from "./approvals";
import { Args } from "./args";

const at = Date.now();
const PUSH = { id: "apr_1", grant_id: "tok_1", grant_name: "roll CLI", product: "code", action: "deploy", resource: "sam/shop", method: "POST", route: "/{owner}/{repo}/git-receive-pack", path: "/sam/shop.git/git-receive-pack", summary: "", state: "pending", tool: null, created_at: at, expires_at: at + 600_000, fresh_factor_required: true, args: { before_push: true, updates: [{ ref: "refs/heads/main", old: "0".repeat(40), new: "a".repeat(40), action: "write" }] } } as unknown as Approval;

const api = vi.hoisted(() => ({ startFactor: vi.fn(), approve: vi.fn(), addPasskeyHere: vi.fn() }));
vi.mock("@/lib/access-api", async (orig) => ({
  ...(await orig<typeof import("@/lib/access-api")>()),
  accessApi: {
    approvals: async () => [],
    me: async () => ({ kind: "operator", user: { id: "usr_sam", handle: "sam" }, locked: true }),
    notify: async () => ({ chat: null }),
    startFactor: api.startFactor,
    approve: api.approve,
  },
}));
vi.mock("@/lib/access-approvals", async (orig) => ({ ...(await orig<typeof import("@/lib/access-approvals")>()), approvalsApi: { approvals: async () => [PUSH] } }));
vi.mock("@/lib/passkey-here", () => ({ addPasskeyHere: api.addPasskeyHere }));
vi.mock("./shell", async (orig) => ({ ...(await orig<typeof import("./shell")>()), AccessShell: ({ children }: { children: React.ReactNode }) => <main>{children}</main> }));
vi.mock("./names", async (orig) => ({ ...(await orig<typeof import("./names")>()), usePeople: () => [] }));
vi.mock("../agents/use-connection", () => ({ useShownOwner: () => undefined }));

const get = vi.fn();
beforeEach(() => {
  for (const f of [api.startFactor, api.approve, api.addPasskeyHere, get]) f.mockReset();
  vi.stubGlobal("PublicKeyCredential", function PublicKeyCredential() {});
  Object.defineProperty(navigator, "credentials", { configurable: true, value: { get } });
});

/** Somebody new has no second factor: the request they came for goes on once they add a passkey, with a proof of its own. */
it("adds a passkey on the spot and approves the same request with a fresh proof", async () => {
  api.startFactor.mockRejectedValueOnce(new ApiError("add one", 403, "no_second_factor"));
  api.startFactor.mockResolvedValue({ factor: "passkey", passkey: { id: "chl_1", publicKey: { challenge: "YWJj", rpId: "roll.sh" } } });
  get.mockResolvedValue({ id: "key", rawId: new ArrayBuffer(1), type: "public-key", response: { clientDataJSON: new ArrayBuffer(1) } });
  api.approve.mockResolvedValue({ ...PUSH, state: "approved" });
  render(<Approvals focus="apr_1" />);
  // What the CLI says before git sent anything is said to be its word.
  expect(await screen.findByText(/says it will push this/)).toBeTruthy();
  await userEvent.click(screen.getByRole("button", { name: "Approve" }));
  await userEvent.click(await screen.findByRole("button", { name: "Add a passkey and approve" }));
  await waitFor(() => expect(api.approve).toHaveBeenCalledTimes(1));
  expect(api.addPasskeyHere).toHaveBeenCalledTimes(1);
  const [id, , proof] = api.approve.mock.calls[0] as [string, unknown, FactorProof];
  expect([id, "passkey" in proof && proof.passkey.id]).toEqual(["apr_1", "chl_1"]);
});

/** Whoever asks picks the fields and what's in them: none may hide another, or pass for roll's own word. */
it("shows every field of a request, and says what of it isn't there", () => {
  const names = { project: (id: string) => (id === "prj_1" ? "none" : undefined), thing: () => undefined } as never;
  const shown = (args: unknown) => {
    const { container, unmount } = render(<Args args={args} names={names} />);
    const lines = [...container.querySelectorAll("dt")].map((t) => `${t.textContent}: ${t.nextElementSibling!.textContent}`);
    const text = container.textContent!;
    unmount();
    return { lines, text };
  };
  expect(shown({ name: "x", allowed_ips: [], password: null, note: "", masks: {}, rules: [{ allow: "*" }], ids: [1, "… (37 more)"], "…": "… (2 more)" }).lines).toEqual([
    "name: x", "allowed ips: nothing", "password: none", "note: empty", "masks: nothing", "rules 1 allow: *", "ids 1: 1", "ids 2: and 37 more, not kept", "besides: and 2 more, not kept",
  ]);
  expect(shown({ a: "none", b: "hidden, 3 bytes", c: "x\u202ey", d: `1${"\n".repeat(50)}2` }).lines).toEqual(['a: "none"', 'b: "hidden, 3 bytes"', "c: x\\u202ey", `d: "1${"\\n".repeat(50)}2"`]);
  // A project's name is its owner's choice.
  expect(shown({ project: "prj_1" }).lines).toEqual(['project: "none" (prj_1)']);
  // The readable part of each, and what stands beside it.
  const push = { ref: "refs/heads/main", old: "0", new: "a1", action: "write" };
  for (const readable of [{ sql: "select 1" }, { query: "select 1" }, { command: ["GET", "a"] }, { tool: "get", arguments: {} }, { updates: [push] }])
    expect(shown({ ...readable, also: "this" }).lines, JSON.stringify(readable)).toEqual(["also: this"]);
  expect(shown({ statements: [{ sql: "delete from t where a = ?", params: [5] }, { sql: "select 1" }], read_only: false })).toEqual({ lines: ["params: 5", "read only: no"], text: "delete from t where a = ?params5select 1read onlyno" });
  // One that isn't quite it is told field by field.
  expect(shown({ statements: [{ sql: "select 1" }, "… (3 more)"] }).lines).toEqual(["statements 1 sql: select 1", "statements 2: and 3 more, not kept"]);
  expect(shown({ updates: [{ ref: "refs/heads/main" }] }).lines).toEqual(["updates 1 ref: refs/heads/main"]);
  expect(shown({ updates: [{ ...push, force: true }] }).lines).toContain("updates 1 force: yes");
  expect(shown({ updates: [push], before_push: "no" }).lines).toContain('before push: "no"');
  expect(shown({ updates: [{ ...push, new: "a1 and more" }] }).lines).toContain("updates 1 new: a1 and more");
  expect(shown({ command: ["GET", "x… (5000 bytes)"] }).lines).toContain(": cut here, 5000 bytes in all");
  expect(shown({ list: ["5", 5, "null", null] }).lines).toEqual(['list: "5", 5, "null", null']);
  expect(shown({ upload: "image", bytes: 5 }).lines).toEqual(["upload: image", "bytes: 5"]);
  expect(shown({ command: ["SET", "a b", { ex: 5 }] }).text).toBe('SET "a b" {"ex":5}');
});
