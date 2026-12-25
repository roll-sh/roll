import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Catalog, DeviceRequest, Me, OAuthClient, StepUp } from "@/lib/access-api";
import { accountsApi } from "@/lib/accounts-api";
import { withReauth } from "@/lib/reauth";
import { MarkStateProvider } from "../mark-state";
import { Consent as Page } from "./consent";
import { Device } from "./device";

const Consent = (p: Parameters<typeof Page>[0]) => (
  <MarkStateProvider>
    <Page {...p} />
  </MarkStateProvider>
);

const CLIENT: OAuthClient = { id: "https://claude.ai/oauth/claude-code", name: "Claude Code", redirect_uris: ["http://127.0.0.1:33418/callback"], created_at: 1, last_used_at: null };
const ME: Me = { kind: "operator", user: { id: "usr_ada", handle: "ada" }, locked: true };
const CATALOG: Catalog = {
  products: ["postgres", "apps"],
  actions: ["read", "write", "delete", "reveal", "deploy", "admin"],
  presets: [{ id: "agent", name: "Agent", description: "Read", rules: [{ product: "*", resources: "*", actions: { read: "allow" } }] }],
  routes: [],
  operator_only: [],
  api_url: "http://127.0.0.1:7070",
};
const proposal = (rule: StepUp["rule"]): StepUp => ({ id: "stp_abc", connection: { id: "tok_conn", name: "Claude Code on laptop", client_id: CLIENT.id }, rule, waits_for_admin: false });
let client = CLIENT;
let stepUp: () => Promise<StepUp> = async () => proposal({ product: "postgres", resources: [{ id: "pa" }], actions: { delete: "allow" } });
const ASKED: DeviceRequest = { user_code: "XJDS-MRKV", client: CLIENT, created_at: Date.now(), expires_at: Date.now() + 600_000 };
const allowDevice = vi.fn(async (_code: string) => ({ grant_id: "tok_1", pending: false }));
const authorize = vi.fn(async (_c: unknown) => ({ redirect: "http://127.0.0.1:33418/callback?code=x" }));
vi.mock("@/lib/access-api", async (orig) => ({
  ...(await orig<typeof import("@/lib/access-api")>()),
  accessApi: { me: async () => ME, catalog: async () => CATALOG, client: async () => client, stepUp: () => stepUp(), authorize: (c: unknown) => withReauth(() => authorize(c)), device: async () => ASKED, allowDevice: (code: string) => withReauth(() => allowDevice(code)) },
}));
vi.mock("@/lib/code-token", async (orig) => ({ ...(await orig<typeof import("@/lib/code-token")>()), requestSignIn: () => {}, subscribeToken: () => () => {} }));
vi.mock("../code/sign-in", () => ({ SignIn: () => null }));

const search = (scope: string) => ({ client_id: CLIENT.id, redirect_uri: CLIENT.redirect_uris[0], code_challenge: "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM", response_type: "code", scope });

beforeEach(() => {
  authorize.mockClear();
  client = CLIENT;
  stepUp = async () => proposal({ product: "postgres", resources: [{ id: "pa" }], actions: { delete: "allow" } });
});

/** Step-up: a refused call's step-up is shown as roll recorded it, and adding it sends only its id. */
describe("consent: step-up", () => {
  it("shows the one rule and its connection, and adds it by id", async () => {
    render(<Consent search={search("roll:step-up:stp_abc")} />);
    expect(await screen.findByText(/asks for one more permission on .Claude Code on laptop./)).toBeTruthy();
    expect(screen.queryByText(/reaches far/)).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "Add it" }));
    await waitFor(() => expect(authorize).toHaveBeenCalledTimes(1));
    expect(authorize.mock.calls[0][0]).toMatchObject({ step_up: "stp_abc", rules: [], client_id: CLIENT.id });
  });

  it("says when a rule reaches far, and a new connection is one click away", async () => {
    stepUp = async () => proposal({ product: "postgres", resources: "*", actions: { admin: "allow" } });
    render(<Consent search={search("roll:step-up:stp_abc")} />);
    expect(await screen.findByText(/reaches far/)).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: /new connection instead/ }));
    expect(await screen.findByRole("button", { name: /^Allow/ })).toBeTruthy();
  });

  it("is a plain consent when the step-up isn't the person's", async () => {
    stepUp = async () => {
      throw new Error("no such step-up of yours");
    };
    render(<Consent search={search("roll:step-up:stp_abc")} />);
    expect(await screen.findByRole("button", { name: /^Allow/ })).toBeTruthy();
    expect(screen.queryByText(/one more permission/)).toBeNull();
  });
});

/** A website known by its address alone (docs/mcp.md, "Connect your site"). */
describe("consent: a website", () => {
  const site = (redirect: string) => ({ client_id: "https://northwind.dev", redirect_uri: redirect, response_type: "code", state: "s1", code_challenge: search("").code_challenge, code_challenge_method: "S256" });
  beforeEach(() => {
    client = { id: "https://northwind.dev", name: "Northwind", redirect_uris: ["https://northwind.dev"], created_at: 1, last_used_at: null, site: true };
  });

  it("says it isn't roll's and where it's from, and allows it", async () => {
    render(<Consent search={site("https://northwind.dev/api/roll/callback")} />);
    expect(await screen.findByText("Not affiliated with roll.")).toBeTruthy();
    expect(screen.getByText(/is from northwind.dev/)).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: "Allow Northwind" }));
    await waitFor(() => expect(authorize).toHaveBeenCalledTimes(1));
    expect(authorize.mock.calls[0][0]).toMatchObject({ client_id: "https://northwind.dev", redirect_uri: "https://northwind.dev/api/roll/callback", state: "s1" });
  });

  it("never sends anyone anywhere but its own callback page", async () => {
    for (const bad of ["https://evil.example/api/roll/callback", "https://northwind.dev/blog", "https://northwind.dev/api/roll/callback?next=x"]) {
      const page = render(<Consent search={site(bad)} />);
      expect(await screen.findByText(/has to send you back to its own site/)).toBeTruthy();
      expect(screen.queryByRole("button", { name: /Allow/ })).toBeNull();
      page.unmount();
    }
  });
});

/** Somebody who signed in hours ago is asked to confirm it's them, right there, and Allow goes on: these pages have no shell to ask. */
it("asks for the recent proof Allow can take, on the consent page and for a device's code", async () => {
  vi.spyOn(accountsApi, "reauthInfo").mockResolvedValue({ fresh_until: 0, methods: ["totp"] });
  vi.spyOn(accountsApi, "reauth").mockResolvedValue({ fresh_until: Date.now() + 60_000 });
  const stale = Object.assign(new Error("confirm it's you first"), { code: "reauth_required" });
  const confirmed = async (page: React.ReactElement, allow: typeof authorize | typeof allowDevice) => {
    allow.mockRejectedValueOnce(stale);
    const { unmount } = render(page);
    await userEvent.click(await screen.findByRole("button", { name: /^Allow/ }));
    await userEvent.type(await screen.findByLabelText(/Code from your authenticator app/), "123456");
    await waitFor(() => expect(allow).toHaveBeenCalledTimes(2));
    unmount();
  };
  await confirmed(<Consent search={search("agent")} />, authorize);
  await confirmed(
    <MarkStateProvider>
      <Device search={{ code: "XJDS-MRKV" }} />
    </MarkStateProvider>,
    allowDevice,
  );
});
