import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, test } from "vitest";
import { MarkStateProvider } from "@/components/mark-state";
import { RedisPlug } from "./page";

test("what was written is still there after the plug was pulled and pushed back in", async () => {
  render(<MarkStateProvider><RedisPlug /></MarkStateProvider>);
  const name = screen.getByRole("textbox", { name: "Your name" });
  fireEvent.change(name, { target: { value: "Ada" } });
  fireEvent.click(screen.getByRole("button", { name: "Add one to presses" }));
  fireEvent.click(screen.getByRole("button", { name: "The plug. Pull it out." }));

  // In the dark only the plug works.
  const back = await screen.findByRole("button", { name: "Push it back in" }, { timeout: 4000 });
  expect(name.closest("[inert]")).not.toBeNull();
  fireEvent.click(back);

  await waitFor(() => expect(name.closest("[inert]")).toBeNull(), { timeout: 4000 });
  expect(name).toHaveValue("Ada");
  expect(screen.getByText(/^The power was off for .* Ada is still here, and so is your press/)).toBeVisible();
}, 10_000);
