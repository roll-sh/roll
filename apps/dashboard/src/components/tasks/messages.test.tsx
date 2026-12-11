import { act, fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { MarkStateProvider } from "@/components/mark-state";
import type { Message } from "@/lib/tasks-api";
import { MessagesTab } from "./messages";
import { ActionsProvider } from "./ui";

const waiting = { id: "msg_1", target: { type: "url", url: "https://example.com/hook" }, queue: "emails", lane: "default", state: "pending", due_at: Date.now() + 60_000, created_at: 0, updated_at: 0, attempts: 0, retries: 3 } as unknown as Message;
const { tasks } = vi.hoisted(() => ({ tasks: { messages: vi.fn(), queues: vi.fn(), cancelMessages: vi.fn() } }));
vi.mock("@/lib/tasks-api", async (orig) => ({ ...(await orig()), tasks }));

/** A queue's waiting messages are canceled at once, from the filter, after asking. */
it("cancels every waiting message in the chosen queue", async () => {
  tasks.messages.mockResolvedValue({ items: [waiting], cursor: null });
  tasks.queues.mockResolvedValue([{ name: "emails" }]);
  tasks.cancelMessages.mockResolvedValue({ canceled: 12 });
  const asked = vi.spyOn(window, "confirm").mockReturnValue(true);
  render(
    <MarkStateProvider>
      <ActionsProvider>
        <MessagesTab />
      </ActionsProvider>
    </MarkStateProvider>,
  );
  await screen.findByRole("option", { name: "emails" });
  fireEvent.change(screen.getByRole("combobox", { name: "Queue" }), { target: { value: "emails" } });
  const cancel = await screen.findByRole("button", { name: /Cancel waiting/ });
  await act(async () => void fireEvent.click(cancel));
  expect(asked).toHaveBeenCalledWith(expect.stringMatching(/^Cancel every waiting message in emails\?/));
  expect(tasks.cancelMessages).toHaveBeenCalledWith({ queue: "emails", label: undefined });
});
