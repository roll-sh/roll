import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { thread } from "@/test/fixtures";
import { ConfirmHost } from "@/components/confirm-dialog";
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

it("its author edits a comment and deletes one, asked first; others see neither", async () => {
  const edit = vi.fn().mockResolvedValue({});
  const remove = vi.fn().mockResolvedValue({});
  const t = thread({ id: "thr_own", body: "first take" });
  const cm = t.comments[0].id;
  const actions: ThreadActions = { writer: true, open: true, busy: null, reply: vi.fn(), setResolved: vi.fn(), apply: vi.fn(), edit, remove, may: () => ({ edit: true, remove: true }) };
  render(
    <>
      <ConfirmHost />
      <ThreadCard thread={t} actions={actions} />
    </>,
  );
  await userEvent.click(screen.getByRole("button", { name: "Edit this comment" }));
  const box = screen.getByRole("textbox", { name: "Edit the comment" });
  await userEvent.clear(box);
  await userEvent.type(box, "second take");
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  expect(edit).toHaveBeenCalledWith("thr_own", cm, "second take");
  await userEvent.click(screen.getByRole("button", { name: "Delete this comment" }));
  await userEvent.click(await screen.findByRole("button", { name: "Delete" }));
  expect(remove).toHaveBeenCalledWith("thr_own", cm);
  // Someone else's comment: no buttons.
  render(<ThreadCard thread={thread({ id: "thr_theirs" })} actions={{ ...actions, may: () => ({ edit: false, remove: false }) }} />);
  expect(screen.getAllByRole("button", { name: "Edit this comment" })).toHaveLength(1);
});

it("a comment on the lines takes reactions, as the conversation's do", async () => {
  const toggle = vi.fn();
  const t = thread({ id: "thr_react" });
  const reactions = { of: (c?: string) => (c === t.comments[0].id ? [{ emoji: "+1" as const, count: 1, mine: false, people: ["bo"] }] : []), toggle, can: true };
  render(<ThreadCard thread={t} actions={{ writer: true, open: true, busy: null, reply: vi.fn(), setResolved: vi.fn(), apply: vi.fn(), reactions }} />);
  await userEvent.click(screen.getByRole("button", { name: /: 1$/ }));
  expect(toggle).toHaveBeenCalledWith("+1", t.comments[0].id);
});
