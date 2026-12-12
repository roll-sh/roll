import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { api, resetApi } from "@/test/api";
import { ReactionBar, useReactions } from "./reactions";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig()), ...(await import("@/test/api")).apiModule }));

function Bar({ comment }: { comment?: string }) {
  const reactions = useReactions("change", "chg_1", true);
  return <ReactionBar reactions={reactions} comment={comment} />;
}

beforeEach(() => {
  resetApi();
  api.react.mockResolvedValue(null);
});

/** Reactions (GitHub's): a count per kind, pressed when one is yours, its people on hover; the picker
 *  adds one, and pressing yours takes it back. */
it("shows reactions, adds one from the picker and takes yours back", async () => {
  const thumbs = { emoji: "+1" as const, count: 2, mine: true, people: ["ana", "bo"] };
  // The server's answer after each read: then the rocket's in it too (the page reads again after a toggle).
  api.reactions.mockResolvedValueOnce({ subject: [thumbs], comments: {} }).mockResolvedValue({ subject: [thumbs, { emoji: "rocket", count: 1, mine: true, people: ["ana"] }], comments: {} });
  render(<Bar />);
  const mine = await screen.findByRole("button", { name: "Thumbs up: 2, yours" });
  expect(mine).toHaveAttribute("aria-pressed", "true");
  expect(mine.getAttribute("title")).toBe("ana, bo reacted with Thumbs up");

  await userEvent.click(screen.getByRole("button", { name: "Add a reaction" }));
  await userEvent.click(screen.getByRole("menuitem", { name: "Rocket" }));
  expect(api.react).toHaveBeenCalledWith("change", "chg_1", "rocket", true, undefined);
  expect(await screen.findByRole("button", { name: "Rocket: 1, yours" })).toBeTruthy();

  await userEvent.click(screen.getByRole("button", { name: "Thumbs up: 2, yours" }));
  expect(api.react).toHaveBeenLastCalledWith("change", "chg_1", "+1", false, undefined);
});
