import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { thread } from "@/test/fixtures";
import { ThreadCard, type ThreadActions } from "./thread";

it("keeps what a reply says when its row is drawn again, and empties it once sent", async () => {
  const reply = vi.fn().mockResolvedValue({});
  const actions: ThreadActions = { writer: true, open: true, busy: null, reply, setResolved: vi.fn(), apply: vi.fn() };
  const t = thread({ id: "thr_keep" });
  const first = render(<ThreadCard thread={t} actions={actions} />);
  await userEvent.click(screen.getByRole("button", { name: /Reply…/ }));
  await userEvent.type(screen.getByPlaceholderText(/^Reply…/), "half a thought");
  // Expanding context or switching the layout draws the row anew.
  first.unmount();
  render(<ThreadCard thread={t} actions={actions} />);
  // The box closed with its row; opened again, what was written is there.
  await userEvent.click(screen.getByRole("button", { name: /Reply…/ }));
  const box = screen.getByPlaceholderText(/^Reply…/);
  expect(box).toHaveValue("half a thought");
  await userEvent.type(box, "{Control>}{Enter}{/Control}");
  expect(reply).toHaveBeenCalledWith("thr_keep", "half a thought");
  expect(screen.queryByPlaceholderText(/^Reply…/)).toBeNull();
});
