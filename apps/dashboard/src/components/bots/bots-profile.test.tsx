import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { request, T0 } from "@/test/bots";

const bots = vi.hoisted(() => ({ answer: vi.fn(), profile: vi.fn(), forgetProfileEntry: vi.fn(), setProfileSettings: vi.fn() }));
vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: bots }));
vi.mock("@/lib/bots-live", async (orig) => ({ ...(await orig()), useBotStream: () => true }));
const secret = vi.hoisted(() => ({ saveProfileSecret: vi.fn() }));
vi.mock("@/lib/profile-secret", () => secret);

const { ProfileSecretForm } = await import("./space-cards");
const { BotsKeep } = await import("./my-profile");

beforeEach(() => {
  bots.answer.mockReset();
  secret.saveProfileSecret.mockReset().mockResolvedValue(undefined);
});

it("puts a profile secret's value into the person's own secrets, and tells roll code only that it's saved", async () => {
  const r = { ...request({ kind: "approval", title: "Save NPM_TOKEN to your own secrets", options: [{ id: "saved", label: "Save", primary: true }, { id: "decline", label: "Don't save", primary: false }] }), profile_secret: { name: "NPM_TOKEN" } };
  bots.answer.mockResolvedValue({ ...r, state: "answered", answer: { option: "saved", text: null } });
  const saved = vi.fn();
  render(<ProfileSecretForm request={r} owner="ada" onSaved={saved} />);
  await userEvent.type(screen.getByLabelText("Value of NPM_TOKEN"), "npm_s3cret");
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  expect(secret.saveProfileSecret).toHaveBeenCalledExactlyOnceWith("NPM_TOKEN", "npm_s3cret");
  expect(bots.answer).toHaveBeenCalledExactlyOnceWith("ada", r.id, { option: "saved", text: null });
  expect(JSON.stringify(bots.answer.mock.calls)).not.toContain("npm_s3cret");
  expect(saved).toHaveBeenCalled();
});

it("forgets what a bot kept for the person with one press", async () => {
  const pnpm = { id: "ppf_1", kind: "preference" as const, text: "I prefer pnpm", source: { kind: "bot" as const, bot: "acme/rev", turn: "btn_1" }, created_at: T0, updated_at: T0 };
  bots.profile.mockResolvedValue({ preferences: [pnpm], notes: [], other_bots: true });
  bots.forgetProfileEntry.mockResolvedValue(null);
  render(<BotsKeep handle="ada" />);
  const prefs = await screen.findByRole("list", { name: "Preferences" });
  expect(within(prefs).getByText("Saved by @rev", { exact: false })).toBeInTheDocument();
  await userEvent.click(within(prefs).getByRole("button", { name: "Forget" }));
  expect(bots.forgetProfileEntry).toHaveBeenCalledExactlyOnceWith("ppf_1");
  expect(screen.queryByText("I prefer pnpm")).toBeNull();
});
