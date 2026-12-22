import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import type { BotRow } from "@/lib/bots-api";
import { T0 } from "@/test/bots";

const askBot = vi.hoisted(() => vi.fn());
const composeGoal = vi.hoisted(() => vi.fn());
vi.mock("@/lib/bots-palette", async (orig) => ({ ...(await orig()), askBot }));
vi.mock("@/lib/agents-compose", async (orig) => ({ ...(await orig()), composeGoal }));
vi.mock("../agents/use-connection", async (orig) => ({ ...(await orig()), useShownOwner: () => ({ owner: "acme", admin: false }) }));
const { HomePrompt } = await import("./home-prompt");
const { resetTeam } = await import("@/lib/bots-team");
const { teammatePanel } = await import("@/lib/bots-panel");

const bot = (handle: string, name: string) => ({ id: `bot_${handle}`, owner: "acme", handle, display_name: name, avatar: { kind: "generated" }, state: "active", estop: false, busy: 0, display: "done", waiting: null, updated_at: T0, created_at: T0, chat: null, reports_to: null }) as unknown as BotRow;

it("says it in the picked bot's chat and opens it there, or hands it to the agents", async () => {
  askBot.mockRejectedValueOnce(new Error("Rev is paused")).mockResolvedValue({});
  resetTeam({ status: "ready", owners: ["acme"], bots: [bot("fixer", "Fixer"), bot("rev", "Rev")], sessions: {} });
  const user = userEvent.setup();
  render(<HomePrompt agents={null} problem={null} ideas={[]} />);
  await user.click(await screen.findByRole("radio", { name: "Rev" }));
  await user.type(screen.getByRole("textbox"), "Look at the open pull requests{Enter}");
  // Refused: why, and the words stay.
  expect(await screen.findByText(/Rev is paused/)).toBeInTheDocument();
  expect(screen.getByRole("textbox")).toHaveValue("Look at the open pull requests");
  await user.type(screen.getByRole("textbox"), "{Enter}");
  await waitFor(() => expect(teammatePanel.get().view).toMatchObject({ kind: "bot", owner: "acme", handle: "rev" }));
  expect(askBot).toHaveBeenLastCalledWith("acme", "rev", "Look at the open pull requests");
  expect(screen.getByRole("textbox")).toHaveValue("");

  await user.click(screen.getByRole("radio", { name: "Agents" }));
  await user.type(screen.getByRole("textbox"), "Tidy the docs{Enter}");
  expect(composeGoal).toHaveBeenCalledWith("acme", "Tidy the docs");
});
