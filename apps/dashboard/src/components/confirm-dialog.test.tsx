import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it } from "vitest";
import { ConfirmHost, confirmAction } from "./confirm-dialog";

/** What can't be undone waits for its name: the button does nothing until it's typed exactly. */
it("asks for the name before a delete that can't be undone", async () => {
  render(<ConfirmHost />);
  let answer: Promise<boolean> | undefined;
  act(() => {
    answer = confirmAction("Delete orders with all of its topics and data? This can't be undone.", { word: "orders" });
  });
  const remove = await screen.findByRole("button", { name: "Delete" });
  expect((remove as HTMLButtonElement).disabled).toBe(true);
  await userEvent.type(screen.getByLabelText(/to confirm/), "order");
  expect((remove as HTMLButtonElement).disabled).toBe(true);
  await userEvent.type(screen.getByLabelText(/to confirm/), "s");
  await waitFor(() => expect((remove as HTMLButtonElement).disabled).toBe(false));
  await userEvent.click(remove);
  await expect(answer).resolves.toBe(true);
});
