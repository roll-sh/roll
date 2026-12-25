import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { request, T0 } from "@/test/bots";

const bots = vi.hoisted(() => ({ answer: vi.fn(), profile: vi.fn(), forgetProfileEntry: vi.fn(), confirmProfileEntry: vi.fn(), setProfileSettings: vi.fn(), editProfileEntry: vi.fn(), forgetProfileFacts: vi.fn() }));
vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: bots }));
vi.mock("@/lib/bots-live", async (orig) => ({ ...(await orig()), useBotStream: () => true }));
const secret = vi.hoisted(() => ({ saveProfileSecret: vi.fn() }));
vi.mock("@/lib/profile-secret", () => secret);
const conns = vi.hoisted(() => ({ api: { list: vi.fn(), start: vi.fn(), disconnect: vi.fn() }, leave: { to: vi.fn() } }));
const confirm = vi.hoisted(() => ({ confirmAction: vi.fn() }));
vi.mock("@/components/confirm-dialog", () => confirm);
vi.mock("@/lib/my-connections", async (orig) => ({ ...(await orig()), myConnectionsApi: conns.api, leave: conns.leave }));

const { ConnectCard, ProfileSecretForm } = await import("./space-cards");
const { BotsKeep } = await import("./my-profile");
const { RequestWords, useAnswer } = await import("./request-answer");

beforeEach(() => {
  bots.answer.mockReset();
  secret.saveProfileSecret.mockReset().mockResolvedValue(undefined);
  conns.api.list.mockReset().mockResolvedValue([]);
  conns.api.start.mockReset();
  conns.leave.to.mockReset();
});

function Connect({ request: r }: { request: Parameters<typeof ConnectCard>[0]["request"] }) {
  const x = useAnswer(r, "ada", () => {});
  return <ConnectCard request={r} handle="pal" answering={x} />;
}

it("connects the person's own Linear from their bot's card, and answers it connected once they're back", async () => {
  const r = { ...request({ kind: "approval", title: "Connect your Linear", options: [{ id: "connected", label: "Connected", primary: true }, { id: "decline", label: "Not now", primary: false }] }), profile_connect: { service: "linear", url: null, name: "linear", shown: "Linear" } };
  conns.api.start.mockResolvedValue({ upstream: "mcpu_1", name: "linear", personal: true, connected: false, authorize_url: "https://linear.app/oauth/authorize?state=s" });
  window.history.replaceState(null, "", "/dashboard/bots/ada/pal");
  const first = render(<Connect request={r} />);
  await userEvent.click(screen.getByRole("button", { name: "Sign in to Linear" }));
  expect(conns.api.start).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ service: "linear" }), "/dashboard/bots/ada/pal");
  expect(conns.leave.to).toHaveBeenCalledExactlyOnceWith("https://linear.app/oauth/authorize?state=s");
  expect(bots.answer).not.toHaveBeenCalled();
  first.unmount();
  // Back from Linear, signed in: the card says so to the bot, and the address is tidied.
  bots.answer.mockResolvedValue({ ...r, state: "answered", answer: { option: "connected", text: null } });
  window.history.replaceState(null, "", "/dashboard/bots/ada/pal?mcp_connect=connected&mcp_upstream=linear");
  render(<Connect request={r} />);
  await waitFor(() => expect(bots.answer).toHaveBeenCalledExactlyOnceWith("ada", r.id, { option: "connected", text: null }));
  expect(window.location.search).toBe("");
});

it("puts a profile secret's value into the person's own secrets, and tells roll code only that it's saved", async () => {
  const r = { ...request({ kind: "approval", title: "Save NPM_TOKEN to your own secrets", options: [{ id: "saved", label: "Save", primary: true }, { id: "decline", label: "Don't save", primary: false }] }), profile_secret: { name: "NPM_TOKEN", project: "prj_me", environment: "profile", command: "roll secrets set NPM_TOKEN --project prj_me --env profile" } };
  bots.answer.mockResolvedValue({ ...r, state: "answered", answer: { option: "saved", text: null } });
  const saved = vi.fn();
  render(<ProfileSecretForm request={r} owner="ada" onSaved={saved} />);
  await userEvent.type(screen.getByLabelText("Value of NPM_TOKEN"), "npm_s3cret");
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  expect(secret.saveProfileSecret).toHaveBeenCalledExactlyOnceWith(r.profile_secret, "npm_s3cret");
  expect(bots.answer).toHaveBeenCalledExactlyOnceWith("ada", r.id, { option: "saved", text: null });
  expect(JSON.stringify(bots.answer.mock.calls)).not.toContain("npm_s3cret");
  expect(saved).toHaveBeenCalled();
});

it("forgets what a bot kept for the person with one press", async () => {
  const pnpm = { id: "ppf_1", kind: "preference" as const, text: "I prefer pnpm", source: { kind: "bot" as const, bot: "acme/rev", turn: "btn_1" }, pending: false, created_at: T0, updated_at: T0 };
  bots.profile.mockResolvedValue({ preferences: [pnpm], notes: [], other_bots: true, secrets: null });
  bots.forgetProfileEntry.mockResolvedValue(null);
  render(<BotsKeep handle="ada" />);
  const prefs = await screen.findByRole("list", { name: "Preferences" });
  expect(within(prefs).getByText("Saved by @rev", { exact: false })).toBeInTheDocument();
  await userEvent.click(within(prefs).getByRole("button", { name: "Forget" }));
  expect(bots.forgetProfileEntry).toHaveBeenCalledExactlyOnceWith("ppf_1");
  expect(screen.queryByText("I prefer pnpm")).toBeNull();
});

it("keeps what a bot asked to remember only when the person says so", async () => {
  const short = { id: "ppf_2", kind: "preference" as const, text: "Short PRs", source: { kind: "bot" as const, bot: "acme/rev", turn: "btn_1" }, pending: true, created_at: T0, updated_at: T0 };
  bots.profile.mockResolvedValue({ preferences: [short], notes: [], other_bots: true, secrets: null });
  bots.confirmProfileEntry.mockResolvedValue({ ...short, pending: false });
  render(<BotsKeep handle="ada" />);
  const prefs = await screen.findByRole("list", { name: "Preferences" });
  expect(within(prefs).getByText(/Waiting for you/)).toBeInTheDocument();
  await userEvent.click(within(prefs).getByRole("button", { name: "Keep" }));
  expect(bots.confirmProfileEntry).toHaveBeenCalledExactlyOnceWith("ppf_2");
  await waitFor(() => expect(within(prefs).queryByText(/Waiting for you/)).toBeNull());
});

it("edits what the person's own bot learned about their setup, and forgets it all at once", async () => {
  const repo = { id: "ppf_3", kind: "fact" as const, text: "acme/api is the backend", source: { kind: "bot" as const, bot: "ada/pal", turn: "btn_1" }, pending: false, created_at: T0, updated_at: T0 };
  bots.profile.mockResolvedValue({ preferences: [], notes: [], facts: [repo], forgotten: [], other_bots: true, secrets: null });
  bots.editProfileEntry.mockImplementation(async (id: string, text: string) => ({ ...repo, id, text, source: { kind: "person" } }));
  bots.forgetProfileFacts.mockResolvedValue(null);
  confirm.confirmAction.mockResolvedValue(true);
  render(<BotsKeep handle="ada" />);
  const facts = await screen.findByRole("list", { name: "What they know about your setup" });
  expect(within(facts).getByText("Learned by @pal", { exact: false })).toBeInTheDocument();
  await userEvent.click(within(facts).getByRole("button", { name: "Edit" }));
  const box = within(facts).getByLabelText("Edit: acme/api is the backend");
  await userEvent.clear(box);
  await userEvent.type(box, "acme/api is the Go backend{Enter}");
  expect(bots.editProfileEntry).toHaveBeenCalledExactlyOnceWith("ppf_3", "acme/api is the Go backend");
  expect(await within(facts).findByText("acme/api is the Go backend")).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: "Forget everything" }));
  expect(bots.forgetProfileFacts).toHaveBeenCalledOnce();
  await waitFor(() => expect(screen.queryByRole("list", { name: "What they know about your setup" })).toBeNull());
});

it("says every approval in the server's own words, unless it knows the change or the bot's thread asks", () => {
  const ask = (title: string, over: object = {}) => request({ kind: "approval", title, body: "What it is.\n\n- one\n- two", ...over });
  const cards = [
    ask("@rev asks you to approve in advance, for a routine: deploy web to staging", { manage: { action: "routine.standing", bot: "rev", by: "rev", lead: null } }),
    ask("@rev changed a routine after reading outside text: confirm it before it runs again", { manage: { action: "routine.confirm", bot: "rev", by: "rev", lead: null } }),
    ask("Import ada/site as acme/site (private) and give @rev write", { github: { action: "something_new" } }),
    ask("Create org acme (Acme) with you as its admin", { org: { name: "acme", display_name: "Acme" } }),
    ask("@rev wants to make the repo notes in acme", { place: { what: "the repo notes", ask: false, visibility: "private" } }),
    ask("Connect your Linear", { profile_connect: { service: "linear", url: null, name: "linear", shown: "Linear" } }),
  ];
  for (const r of cards) {
    const { unmount } = render(<RequestWords request={r} handle="rev" />);
    expect(screen.getByText(r.title)).toBeVisible();
    expect(screen.getByText("What it is.")).toBeVisible();
    expect(screen.queryByText(/lead goals|becomes a manager|asks to go ahead|wants to (run|change)/)).toBeNull();
    unmount();
  }
});
