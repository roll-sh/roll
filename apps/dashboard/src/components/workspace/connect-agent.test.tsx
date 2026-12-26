import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";

// The popup's code comes when the test says so.
const gate = vi.hoisted(() => {
  let open = () => {};
  const code = new Promise<void>((r) => (open = r));
  return { code, open: () => open() };
});
vi.mock("./connect-agent-popover", async () => {
  await gate.code;
  return { ConnectAgentPopover: ({ openAtOnce }: { openAtOnce: boolean }) => (openAtOnce ? <p role="dialog">One prompt</p> : <button aria-label="Connect an agent" />) };
});
const { ConnectAgent } = await import("./connect-agent");

it("a press on Connect an agent opens it, also when its code comes while the button is down", async () => {
  render(<ConnectAgent prominent />);
  const user = userEvent.setup();
  await user.hover(screen.getByRole("button", { name: "Connect an agent" }));
  await user.pointer({ keys: "[MouseLeft>]", target: screen.getByRole("button", { name: "Connect an agent" }) });
  gate.open();
  await act(() => new Promise((r) => setTimeout(r, 50)));
  await user.pointer({ keys: "[/MouseLeft]", target: screen.getByRole("button", { name: "Connect an agent" }) });
  expect((await screen.findByRole("dialog")).textContent).toBe("One prompt");
});
