import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Catalog, DeviceRequest, Me, OAuthClient, Rule, StepUp } from "@/lib/access-api";
import { accountsApi } from "@/lib/accounts-api";
import { deploysUnasked, startOf } from "@/lib/consent";
import { withReauth } from "@/lib/reauth";
import { MarkStateProvider } from "../mark-state";
import { Consent as Page } from "./consent";
import { Device as DevicePage } from "./device";

type Search = Parameters<typeof Page>[0];
const Consent = (p: Search) => (
  <MarkStateProvider>
    <Page {...p} />
  </MarkStateProvider>
);
const Device = (p: Search) => (
  <MarkStateProvider>
    <DevicePage {...p} />
  </MarkStateProvider>
);

const CLIENT: OAuthClient = { id: "https://claude.ai/oauth/claude-code", name: "Claude Code", redirect_uris: ["http://127.0.0.1:33418/callback"], created_at: 1, last_used_at: null };
const ME: Me = { kind: "operator", user: { id: "usr_ada", handle: "ada" }, locked: true };
const FULL: Rule[] = [{ product: "*", resources: "*", actions: { read: "allow", write: "allow", delete: "allow", reveal: "allow", deploy: "allow", admin: "allow" } }];
const READS: Rule[] = [{ product: "*", resources: "*", actions: { read: "allow" } }];
const CATALOG: Catalog = {
  products: ["postgres", "apps"],
  actions: ["read", "write", "delete", "reveal", "deploy", "admin"],
  presets: [
    { id: "read-only", name: "Read-only", description: "", rules: READS },
    { id: "agent", name: "Agent", description: "", rules: [{ product: "*", resources: "*", actions: { read: "allow", write: "allow", delete: "ask" } }] },
    { id: "full", name: "Full access", description: "", rules: FULL },
  ],
  routes: [],
  operator_only: [],
  api_url: "http://127.0.0.1:7070",
};
const proposal = (rule: StepUp["rule"]): StepUp => ({ id: "stp_abc", connection: { id: "tok_conn", name: "Claude Code on laptop", client_id: CLIENT.id }, rule, waits_for_admin: false });
const CLI: OAuthClient = { id: "roll-cli", name: "roll CLI", first_party: true, redirect_uris: ["http://127.0.0.1:7878/callback"], created_at: 1, last_used_at: null };
const ASK_FIRST: Rule[] = [{ product: "*", resources: "*", actions: { read: "allow", write: "ask", deploy: "ask" } }];
const CLI_CATALOG: Catalog = {
  ...CATALOG,
  presets: [
    ...CATALOG.presets,
    { id: "developer", name: "Developer's CLI", description: "", cli_only: true, rules: ASK_FIRST },
  ],
};
const ASKED: DeviceRequest = { user_code: "XJDS-MRKV", client: CLI, scope: "developer", network: "203.0.113.0/24", same_network: false, created_at: Date.now(), expires_at: Date.now() + 600_000 };
const allowDevice = vi.fn(async (_code: string, _a: { rules: Rule[] }) => ({ pending: false }));
let client = CLIENT;
let catalog = CATALOG;
let stepUp: () => Promise<StepUp> = async () => proposal({ product: "postgres", resources: [{ id: "pa" }], actions: { delete: "allow" } });
const authorize = vi.fn(async (_c: unknown) => ({ redirect: "http://127.0.0.1:33418/callback?code=x" }));
vi.mock("@/lib/access-api", async (orig) => ({
  ...(await orig<typeof import("@/lib/access-api")>()),
  accessApi: { me: async () => ME, catalog: async () => catalog, client: async () => client, device: async () => ASKED, allowDevice: (code: string, a: { rules: Rule[] }) => withReauth(() => allowDevice(code, a)), stepUp: () => stepUp(), authorize: (c: unknown) => withReauth(() => authorize(c)) },
}));
vi.mock("@/lib/code-token", async (orig) => ({ ...(await orig<typeof import("@/lib/code-token")>()), requestSignIn: () => {}, subscribeToken: () => () => {} }));
vi.mock("../code/sign-in", () => ({ SignIn: () => null }));

const search = (scope: string) => ({ client_id: client.id, redirect_uri: client.redirect_uris[0], code_challenge: "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM", response_type: "code", scope });

beforeEach(() => {
  authorize.mockClear();
  allowDevice.mockClear();
  client = CLIENT;
  catalog = CATALOG;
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

/** The consent screen says it wherever it's so: an Allow that also puts things live with nobody asked. */
describe("consent: deploying to production", () => {
  const rule = (r: Partial<Rule>): Rule[] => [{ product: "*", resources: "*", actions: { deploy: "allow" }, ...r }];
  it("is said when a rule allows it outright there", () => {
    expect(deploysUnasked(rule({}))).toBe(true);
    expect(deploysUnasked(rule({ product: "apps", environments: ["prod*"] }))).toBe(true);
  });
  it("isn't when it asks, or reaches other environments or products only", () => {
    expect(deploysUnasked(rule({ actions: { deploy: "ask" } }))).toBe(false);
    expect(deploysUnasked(rule({ environments: ["staging"] }))).toBe(false);
    expect(deploysUnasked(rule({ unprotected: true }))).toBe(false);
    expect(deploysUnasked(rule({ product: "redis" }))).toBe(false);
  });
});

/** `roll login`: one question, and what it starts from depends on where the answer goes. */
describe("consent: roll's own CLI", () => {
  beforeEach(() => {
    client = CLI;
    catalog = CLI_CATALOG;
  });
  const sent = (call: unknown) => (call as { rules: Rule[] }).rules;

  it("starts from full access where the answer stays on this computer, and one click makes it ask first", async () => {
    render(<Consent search={search("developer")} />);
    expect((await screen.findByRole("radio", { name: "Full access" })).getAttribute("aria-checked")).toBe("true");
    await userEvent.click(screen.getByRole("radio", { name: "Ask first" }));
    await userEvent.click(screen.getByRole("button", { name: /^Allow/ }));
    await waitFor(() => expect(authorize).toHaveBeenCalledTimes(1));
    expect(sent(authorize.mock.calls[0][0])).toEqual(ASK_FIRST);
  });

  it("never starts there with a code, which anybody can send, whatever it asked for", async () => {
    render(<Device search={{ code: "XJDS-MRKV" }} />);
    expect((await screen.findByRole("radio", { name: "Ask first" })).getAttribute("aria-checked")).toBe("true");
    expect(screen.getByText("XJDS-MRKV")).toBeTruthy();
    expect(screen.getByText(/another network/)).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: /^Allow/ }));
    await waitFor(() => expect(allowDevice).toHaveBeenCalledTimes(1));
    expect(sent(allowDevice.mock.calls[0][1])).toEqual(ASK_FIRST);
  });
});

/** An agent is connected with one yes, with full access; what isn't on this computer starts from asking first. */
describe("consent: what it starts from", () => {
  const presets = CATALOG.presets;
  const every = "read-only agent full";
  it("is one yes to full access for an app on this computer", async () => {
    render(<Consent search={search(every)} />);
    expect((await screen.findByRole("radio", { name: "Full access" })).getAttribute("aria-checked")).toBe("true");
    await userEvent.click(screen.getByRole("button", { name: "Allow Claude Code" }));
    await waitFor(() => expect(authorize).toHaveBeenCalledTimes(1));
    expect((authorize.mock.calls[0][0] as { rules: Rule[] }).rules).toEqual(FULL);
  });
  it("keeps to less when the app asked for less, and asks first for a site, or where an admin would have to approve", () => {
    expect(startOf("", presets, { here: true })?.id).toBe("full");
    expect(startOf("read-only", presets, { here: true })?.id).toBe("read-only");
    expect(startOf("full", presets, { here: false })?.id).toBe("agent");
    expect(startOf(every, presets, { here: false })?.id).toBe("agent");
    expect(startOf("", presets, { here: true }, () => true)?.id).toBe("agent");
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
  await confirmed(<Device search={{ code: "XJDS-MRKV" }} />, allowDevice);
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
