import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { previewsApi, type AskableBot } from "@/lib/previews-api";
import { AskBot } from "./preview-ask-bot";

vi.mock("@/lib/previews-api", async (orig) => {
  const real = await orig<typeof import("@/lib/previews-api")>();
  return { ...real, previewsApi: { ...real.previewsApi, askable: vi.fn(), askBot: vi.fn() } };
});

const bot = (name: string, over: Partial<AskableBot> = {}): AskableBot => ({ name, owner: "acme", display_name: name, role: "Fixes what it's asked", avatar: null, busy: 0, ...over });

/** On a note, the viewer picks one of the bots roll says they may ask, says what they want, and
 * roll is asked once with the note; a note from outside the team needs their own words, and a
 * preview nobody is asked about says why. */
it("asks the picked bot about a note, with the viewer's words", async () => {
  vi.mocked(previewsApi.askable).mockResolvedValue({ bots: [bot("rev"), bot("lint", { hold: "paused" })] });
  vi.mocked(previewsApi.askBot).mockResolvedValue({ comment: "cmt_1", bot: "lint", session: "bss_1", turn: "btn_1" });
  const asked = vi.fn();
  const { unmount } = render(<AskBot previewId="pv_1" note="rv_1" onAsked={asked} />);
  fireEvent.click(screen.getByRole("button", { name: "Ask a bot" }));
  const bots = await screen.findByRole("listbox", { name: "Which bot" });
  expect(within(bots).getAllByText("bot")).toHaveLength(2);
  expect(within(bots).getByText("on hold: paused")).toBeTruthy();
  fireEvent.click(within(bots).getByText("@lint"));
  fireEvent.change(screen.getByLabelText("What you're asking"), { target: { value: " fix the button " } });
  fireEvent.click(screen.getByRole("button", { name: "Ask" }));
  await waitFor(() => expect(asked).toHaveBeenCalledWith(expect.objectContaining({ bot: "lint" })));
  expect(previewsApi.askBot).toHaveBeenCalledWith("pv_1", { bot: "lint", note: "rv_1", text: "fix the button", key: expect.any(String) });
  expect(screen.getByRole("button", { name: "Asked @lint" })).toBeTruthy();
  expect(screen.queryByRole("dialog")).toBeNull();
  unmount();

  // An outsider's note is never quoted: nothing to ask without the viewer's own words.
  render(<AskBot previewId="pv_1" note="rv_2" outside />);
  fireEvent.click(screen.getByRole("button", { name: "Ask a bot" }));
  await screen.findByRole("listbox", { name: "Which bot" });
  expect((screen.getByRole("button", { name: "Ask" }) as HTMLButtonElement).disabled).toBe(true);
  fireEvent.change(screen.getByLabelText("What you're asking"), { target: { value: "look at the checkout" } });
  expect((screen.getByRole("button", { name: "Ask" }) as HTMLButtonElement).disabled).toBe(false);
});

it("says why nobody is asked on a fork's preview", async () => {
  vi.mocked(previewsApi.askable).mockResolvedValue({ bots: [], why: "a fork's preview asks no bot" });
  render(<AskBot previewId="pv_1" />);
  fireEvent.click(screen.getByRole("button", { name: "Ask a bot" }));
  expect(await screen.findByText("Nobody to ask here: a fork's preview asks no bot.")).toBeTruthy();
  expect(screen.queryByRole("button", { name: "Ask" })).toBeNull();
});
