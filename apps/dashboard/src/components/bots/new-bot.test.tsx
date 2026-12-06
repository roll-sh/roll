import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactNode } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { BotRow, OwnerBotSettings } from "@/lib/bots-api";
import { session, turn } from "@/test/bots";

const bots = vi.hoisted(() => ({ handleFree: vi.fn(), create: vi.fn(), startSession: vi.fn(), session: vi.fn(), message: vi.fn() }));
vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: bots }));
vi.mock("@/components/app-shell", () => ({ AppShell: ({ children }: { children: ReactNode }) => children }));
vi.mock("@/lib/org-scope", async (orig) => ({ ...(await orig()), useOrgs: () => ({ orgs: [], status: "ready" }) }));
vi.mock("./app-ui", async (orig) => ({ ...(await orig()), useWho: () => ({ status: "in", handle: "ada" }) }));

const settings: OwnerBotSettings = {
  default_credential: "auto",
  default_endpoint: null,
  unattended: "auto",
  unattended_endpoint: null,
  asker_fallback: null,
  personal_bots: true,
  second_person: false,
  estop: false,
  estop_by: null,
  estop_at: null,
  digest_hour: 9,
  tz: "UTC",
  effective_default: "owner_plan",
  updated_by: null,
  updated_at: null,
} as unknown as OwnerBotSettings;
vi.mock("./owner-context", async (orig) => ({
  ...(await orig()),
  useOwnerContext: () => ({
    owner: "ada",
    org: false,
    settings,
    pool: null,
    options: { homes: [{ home: { kind: "sandbox", size: "small" }, label: "A private sandbox", online: true, providers: [] }], endpoints: [], repos: [{ repo: "ada/web", level: "write" }], manage: true },
  }),
}));

const { NewBot } = await import("./new-bot");

beforeEach(() => {
  for (const f of Object.values(bots)) f.mockReset();
  bots.handleFree.mockResolvedValue(true);
});

describe("making a bot", () => {
  it("makes it first, then tries it in a test chat on the made bot", async () => {
    const made = { id: "bot_rev", owner: "ada", handle: "rev", display_name: "Rev", avatar: { kind: "generated", seed: null } } as BotRow;
    bots.create.mockResolvedValue(made);
    bots.startSession.mockResolvedValue(session({ owner: "ada", subject: { kind: "test", id: "bss_9", repo: "ada/web", number: null, title: "Test chat" } as never, turns: [turn({ state: "done", message: "hello", reply: "Hi." })] }));
    render(<NewBot owner="ada" />);

    // Before it's made there's nothing to try.
    await userEvent.type(await screen.findByRole("textbox", { name: "Name" }), "Rev");
    expect(screen.getByText(/once it's made/)).toBeInTheDocument();
    expect(screen.queryByRole("textbox", { name: "Message @rev" })).toBeNull();

    await userEvent.click(screen.getByRole("button", { name: "Make bot" }));
    expect(bots.create).toHaveBeenCalledWith("ada", expect.objectContaining({ handle: "rev", display_name: "Rev" }));
    expect(await screen.findByRole("heading", { name: "Rev is made" })).toBeInTheDocument();
    expect(screen.getByRole("link", { name: /Open @rev/ })).toHaveAttribute("href", "/app/bots/ada/rev");

    await userEvent.type(screen.getByRole("textbox", { name: "Message @rev" }), "hello{Enter}");
    expect(bots.startSession).toHaveBeenCalledWith("ada", "rev", { subject: { kind: "test" }, message: "hello", key: expect.any(String) });
    expect(await screen.findByText("Hi.")).toBeInTheDocument();
  });
});
