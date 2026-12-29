import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { BotRow, BotCreate } from "@/lib/bots-api";

const bots = vi.hoisted(() => ({ handleFree: vi.fn(), create: vi.fn(), options: vi.fn() }));
vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: bots }));
vi.mock("@/lib/org-scope", async (orig) => ({ ...(await orig()), useOrgs: () => ({ orgs: [], status: "ready", scope: "personal" }) }));
vi.mock("@/lib/viewer", async (orig) => ({ ...(await orig()), useViewer: () => ({ status: "signed_in", handle: "ada" }) }));
const options = {
  homes: [{ home: { kind: "sandbox", size: "small" }, label: "A private sandbox", online: true, providers: [{ id: "claude", name: "Claude", auth: "ready", models: [{ id: "opus", name: "Opus", default: true, efforts: ["low", "medium", "high"] }] }] }],
  endpoints: [],
  repos: [{ repo: "ada/web", level: "write" }],
  manage: true,
};

const { NewBotDialog } = await import("./new-bot");
const { setNewBotOpen } = await import("./new-bot-open");
const { teammatePanel, closeTeammate } = await import("@/lib/bots-panel");
const { resetTeam, useTeam } = await import("@/lib/bots-team");

const made = (b: BotCreate) => ({ id: `bot_${b.handle}`, owner: "ada", handle: b.handle, display_name: b.display_name, avatar: b.avatar }) as unknown as BotRow;

function Team() {
  return <p data-testid="team">{useTeam().bots.map((b) => b.handle).join(",")}</p>;
}

beforeEach(() => {
  for (const f of Object.values(bots)) f.mockReset();
  bots.options.mockResolvedValue(options);
  bots.handleFree.mockImplementation((_o: string, h: string) => Promise.resolve(h !== "rev"));
  bots.create.mockImplementation((_o: string, b: BotCreate) => Promise.resolve(made(b)));
  resetTeam({ status: "ready", owners: ["ada"], bots: [], sessions: {} });
  closeTeammate();
  setNewBotOpen({ owner: "ada" });
});

describe("making a bot", () => {
  it("keeps the opt-out when a failed lookup is retried", async () => {
    bots.options.mockRejectedValueOnce(new Error("Couldn’t load repositories"));
    render(<NewBotDialog />);
    const full = await screen.findByRole("switch", { name: "Full access" });
    expect(full).toBeChecked();
    await userEvent.click(full);
    await userEvent.type(await screen.findByRole("textbox", { name: "Name" }), "Ivy{Enter}");
    expect(await screen.findByRole("alert")).toHaveTextContent("Couldn’t load repositories");
    expect(bots.create).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole("button", { name: "Create" }));
    await vi.waitFor(() => expect(bots.create).toHaveBeenCalledExactlyOnceWith("ada", expect.objectContaining({ handle: "ivy", access: [] })));
  });

  it("makes one from only a name, everything else defaulted, and opens its panel", async () => {
    bots.options.mockResolvedValue({ ...options, repos: [] });
    render(
      <>
        <NewBotDialog />
        <Team />
      </>,
    );
    await userEvent.type(await screen.findByRole("textbox", { name: "Name" }), "Rev{Enter}");

    // @rev is taken: the handle is made unique without asking.
    await vi.waitFor(() => expect(bots.create).toHaveBeenCalled());
    expect(bots.create).toHaveBeenCalledWith(
      "ada",
      expect.objectContaining({
        handle: "rev-2",
        display_name: "Rev",
        provider: "claude",
        model: "opus",
        effort: "medium",
        credential: "inherit",
        home: { kind: "sandbox", size: "small" },
        // Ada's own bot is hers alone: in an org it shows as "@ada's bot" (§4.7).
        visibility: "members",
        can_lead: false,
        access: { mode: "full" },
      }),
    );
    await vi.waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(teammatePanel.get()).toMatchObject({ open: true, view: { kind: "bot", owner: "ada", handle: "rev-2" } });
    expect(screen.getByTestId("team")).toHaveTextContent("rev-2");
  });

  it("saves the face, colour and role chosen", async () => {
    render(<NewBotDialog />);
    await userEvent.type(await screen.findByRole("textbox", { name: "Name" }), "Ivy");
    const faces = within(screen.getByRole("radiogroup", { name: "Face" }));
    const first = faces.getAllByRole("radio");
    await userEvent.click(screen.getByRole("button", { name: "All 36" }));
    const extra = faces.getAllByRole("radio").find((face) => !first.includes(face))!;
    const seed = extra.getAttribute("value");
    await userEvent.click(extra);
    await userEvent.click(screen.getByRole("button", { name: "Show fewer" }));
    expect(faces.getByRole("radio", { checked: true })).toHaveAttribute("value", seed);
    await userEvent.click(within(screen.getByRole("radiogroup", { name: "Colour" })).getByRole("radio", { name: "Violet" }));
    await userEvent.click(within(screen.getByRole("radiogroup", { name: "Role" })).getByRole("radio", { name: /^Reviewer/ }));
    await userEvent.click(screen.getByRole("button", { name: "Create" }));

    await vi.waitFor(() => expect(bots.create).toHaveBeenCalled());
    const sent = bots.create.mock.calls[0][1] as BotCreate;
    expect(seed).toBeTruthy();
    expect(sent.avatar).toEqual({ kind: "generated", seed, color: "violet" });
    expect(sent.role).toMatch(/review/i);
    expect(sent.access).toEqual({ mode: "full" });
    expect(sent.can_lead).toBe(false);
  });

  it("gives it the job its maker wrote, ahead of how its role works", async () => {
    render(<NewBotDialog />);
    await userEvent.type(await screen.findByRole("textbox", { name: "Name" }), "Ivy");
    await userEvent.type(screen.getByRole("textbox", { name: "Job description" }), "Answer every new issue.{Enter}Label it.");
    expect(bots.create).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole("button", { name: "Create" }));

    await vi.waitFor(() => expect(bots.create).toHaveBeenCalled());
    const sent = bots.create.mock.calls[0][1] as BotCreate;
    expect(sent.instructions).toMatch(/^## Your job\n\nAnswer every new issue\.\nLabel it\.\n\n## How you work\n/);
  });

  it("makes a manager that can both lead and write where its maker can", async () => {
    render(<NewBotDialog />);
    await userEvent.type(await screen.findByRole("textbox", { name: "Name" }), "Lead");
    await userEvent.click(within(screen.getByRole("radiogroup", { name: "Role" })).getByRole("radio", { name: /^Manager/ }));
    await userEvent.click(screen.getByRole("button", { name: "Create" }));

    await vi.waitFor(() => expect(bots.create).toHaveBeenCalled());
    const sent = bots.create.mock.calls[0][1] as BotCreate;
    expect(sent.can_lead).toBe(true);
    expect(sent.access).toEqual({ mode: "full" });
  });
});
