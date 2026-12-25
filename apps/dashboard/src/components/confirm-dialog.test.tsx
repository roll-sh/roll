import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { Popover, PopoverPopup, PopoverTrigger } from "./agents/ui/popover";
import { ConfirmHost, confirmAction } from "./confirm-dialog";

vi.mock("@/components/link", () => ({ Link: ({ href, onClick, children }: React.ComponentProps<"a">) => <a href={href} onClick={(e) => (e.preventDefault(), onClick?.(e))}>{children}</a> }));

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

it("lets somebody look at what the question names first, and does nothing then", async () => {
  render(<ConfirmHost />);
  let answer: Promise<boolean> | undefined;
  act(() => {
    answer = confirmAction(["Move cache to docs?", " ", { name: "REDIS_URL", href: "/dashboard/projects/shop?card=secrets&item=/REDIS_URL" }, " can't be read any more."], { action: "Move to docs", danger: false });
  });
  const named = await screen.findByRole("link", { name: "REDIS_URL" });
  expect(named.closest("p")?.textContent?.trim()).toBe("REDIS_URL can't be read any more.");
  await userEvent.click(named);
  await expect(answer).resolves.toBe(false);
});

it("is the only thing that takes keys and presses over a popup, and leaves that as it was when the answer is no", async () => {
  const answered = vi.fn();
  render(
    <>
      <ConfirmHost />
      <main>
        <button>Behind</button>
      </main>
      <Popover>
        <PopoverTrigger>Add a rule</PopoverTrigger>
        <PopoverPopup aria-label="A rule">
          <input aria-label="Name" />
          <button onClick={() => void confirmAction("Replace the rule? The old one is gone.").then(answered)}>Save</button>
        </PopoverPopup>
      </Popover>
    </>,
  );
  const user = userEvent.setup();
  await user.click(screen.getByText("Add a rule"));
  await user.type(await screen.findByLabelText("Name"), "expire");
  const noes: [string, () => Promise<unknown>][] = [
    ["its own button", () => user.click(screen.getByRole("button", { name: "Cancel" }))],
    ["Escape", () => user.keyboard("{Escape}")],
    ["a press beside it", () => user.click(document.querySelector("[data-over] [role=presentation]")!)],
  ];
  for (const [n, [by, no]] of noes.entries()) {
    screen.getByText("Save").focus();
    await user.keyboard("{Enter}");
    const question = await screen.findByRole("dialog", { name: "Replace the rule?" });
    // The safe answer has the focus, Tab stays in the question, and a reader is told of nothing else.
    await waitFor(() => expect(screen.getByRole("button", { name: "Cancel" })).toHaveFocus());
    for (let i = 0; i < 4; i++) {
      await user.tab();
      await waitFor(() => expect(question, by).toContainElement(document.activeElement as HTMLElement));
    }
    expect(screen.queryByRole("textbox"), by).toBeNull();
    expect(screen.queryByRole("button", { name: "Behind" }), by).toBeNull();
    await no();
    await waitFor(() => expect(screen.queryByText("Replace the rule?")).toBeNull());
    expect(answered.mock.calls, by).toEqual(Array(n + 1).fill([false]));
    expect(screen.getByLabelText<HTMLInputElement>("Name").value, by).toBe("expire");
    // After a press Base UI gives it back only where a browser takes `preventScroll`, which jsdom doesn't.
    if (by !== "a press beside it") await waitFor(() => expect(screen.getByText("Save"), by).toHaveFocus());
  }
  // Without a question Escape is the popup's own again.
  await user.keyboard("{Escape}");
  await waitFor(() => expect(screen.queryByLabelText("Name")).toBeNull());
});

/** Whoever pressed Enter to ask presses it again without meaning yes. */
it("starts on no, red or not, unless its yes can be taken back, and a held key answers nothing", async () => {
  render(<ConfirmHost />);
  let answer: Promise<boolean> | undefined;
  /** Whether a browser would press the button with it. */
  const held = (on: HTMLElement) => ["Enter", " "].map((key) => on.dispatchEvent(new KeyboardEvent("keydown", { key, repeat: true, bubbles: true, cancelable: true })));
  act(() => void (answer = confirmAction("Restart web in Production? Visitors wait.", { action: "Restart", danger: false })));
  const no = await screen.findByRole("button", { name: "Cancel" });
  await waitFor(() => expect(document.activeElement).toBe(no));
  expect(held(no)).toEqual([false, false]);
  await userEvent.keyboard("{Enter}");
  await expect(answer).resolves.toBe(false);
  await waitFor(() => expect(screen.queryByRole("button", { name: "Restart" })).toBeNull());
  act(() => void (answer = confirmAction("Take web off the canvas? It runs on.", { action: "Take off", danger: false, startsOnYes: "Undo puts it back" })));
  const yes = await screen.findByRole("button", { name: "Take off" });
  await waitFor(() => expect(document.activeElement).toBe(yes));
  expect(held(yes)).toEqual([false, false]);
  await userEvent.keyboard("{Enter}");
  await expect(answer).resolves.toBe(true);
});

it("never starts a red question on its yes, also when it's asked to", async () => {
  render(<ConfirmHost />);
  for (const [n, options] of [{ danger: true, startsOnYes: "Undo puts it back" }, { startsOnYes: "Undo puts it back" }].entries()) {
    // @ts-expect-error only a question that says it isn't red may ask for it, so the type check fails first
    act(() => void confirmAction(`Delete ${n}? It's gone.`, options));
    await screen.findByRole("dialog", { name: `Delete ${n}?` });
    await waitFor(() => expect(screen.getByRole("button", { name: "Cancel" })).toHaveFocus());
  }
});
