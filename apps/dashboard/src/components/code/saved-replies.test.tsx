import { act, fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { api } from "@/test/api";
import { SavedReplies } from "./saved-replies";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig()), ...(await import("@/test/api")).apiModule }));

/** Saved replies (GitHub's): a comment box picks one in, and saves what's written as a new one. */
it("picks a saved reply into the box and saves what's written", async () => {
  api.savedReplies.mockResolvedValue([{ id: "sr_1", title: "Thanks", body: "Thanks for this!", created_at: 0, updated_at: 0 }]);
  api.saveReply.mockResolvedValue({ id: "sr_2", title: "Later", body: "Next week.", created_at: 0, updated_at: 0 });
  const onPick = vi.fn();
  render(<SavedReplies body="Next week." onPick={onPick} />);
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Saved replies" })));
  await act(async () => void fireEvent.click(await screen.findByRole("menuitem", { name: /Thanks/ })));
  expect(onPick).toHaveBeenCalledWith("Thanks for this!");
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Saved replies" })));
  await act(async () => void fireEvent.click(await screen.findByRole("button", { name: "Save what's written as a reply" })));
  fireEvent.change(screen.getByRole("textbox", { name: "Saved reply title" }), { target: { value: "Later" } });
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Save" })));
  expect(api.saveReply).toHaveBeenCalledWith("Later", "Next week.");
  expect(await screen.findByRole("menuitem", { name: /Later/ })).toBeInTheDocument();
});
