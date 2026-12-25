import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import type { Approval, FactorProof } from "@/lib/access-api";
import { ApiError } from "@/lib/roll-api";
import { Approvals } from "./approvals";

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
