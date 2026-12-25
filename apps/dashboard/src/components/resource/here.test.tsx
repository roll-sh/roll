import { Activity } from "react";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { setToken } from "@/lib/code-token";
import { Look, Looking } from "@/lib/known";
import { showNotice } from "@/lib/notice";
import { useCopies, useShownOnce } from "./here";
import { ShownValue, useShown } from "./values";

vi.mock("@/lib/notice", async (whole) => ({ ...(await whole<object>()), showNotice: vi.fn() }));

const end = vi.fn(async () => {});
/** A part of a page that opens a value that's kept, and one that makes a key and shows it once. */
function Part({ made }: { made: Promise<string> }) {
  const kept = useShown();
  const [key, show] = useShownOnce<string>("the new key");
  return (
    <>
      <button onClick={() => kept.show("DB_URL", "kept-value")}>Open</button>
      <ShownValue of={kept} at="DB_URL" />
      <button onClick={() => void made.then((k) => show(k))}>Make a password</button>
      <button onClick={() => void made.then((k) => show(k, { name: "The key mailer", unseen: "its secret", end }))}>Make a key</button>
      {key && <code>{key}</code>}
    </>
  );
}
/** As the frame keeps a page somebody left: there, and hidden. */
const page = (on: boolean, made = Promise.resolve("new-key")) => (
  <Activity mode={on ? "visible" : "hidden"}>
    <Part made={made} />
  </Activity>
);
const press = async (name: string) => act(async () => void fireEvent.click(screen.getByRole("button", { name })));

it("shows nothing that was opened or made when somebody comes back to a page, nor after a sign-out", async () => {
  const { rerender } = render(page(true));
  for (const leave of [() => (rerender(page(false)), rerender(page(true))), () => act(() => setToken("another"))]) {
    await press("Open");
    await press("Make a key");
    expect(screen.getByText("kept-value")).toBeVisible();
    expect(screen.getByText("new-key")).toBeVisible();
    leave();
    expect(screen.queryByText("kept-value")).toBeNull();
    expect(screen.queryByText("new-key")).toBeNull();
  }
});

it.each([
  ["Make a password", "You left before the new key was shown, and it isn't shown again. Make a new one."],
  ["Make a key", "The key mailer was made after you left, so its secret was never shown. It works all the same."],
])("doesn't keep what's made after they left, and says so until it's read: %s", async (name, text) => {
  vi.mocked(showNotice).mockClear();
  let answer = (_: string) => {};
  const made = new Promise<string>((done) => (answer = done));
  const { rerender } = render(page(true, made));
  await press(name);
  rerender(page(false, made));
  await act(async () => answer("late-key"));
  expect(showNotice).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ text, error: true, stays: true }));
  // Nobody has it and it works, so it can be deleted right there.
  const { action } = vi.mocked(showNotice).mock.lastCall![0]!;
  expect(action?.label).toBe(name === "Make a key" ? "Delete it" : undefined);
  if (action) {
    // It works as long as that fails, so it's said again.
    end.mockRejectedValueOnce(new Error("no answer"));
    await act(async () => action.run());
    expect(end).toHaveBeenCalledOnce();
    expect(showNotice).toHaveBeenCalledTimes(2);
    expect(showNotice).toHaveBeenLastCalledWith(expect.objectContaining({ text, stays: true }));
  }
  rerender(page(true, made));
  expect(screen.queryByText("late-key")).toBeNull();
});

it("says nothing to whoever signs in while it's being made", async () => {
  vi.mocked(showNotice).mockClear();
  let answer = (_: string) => {};
  const made = new Promise<string>((done) => (answer = done));
  const { unmount } = render(page(true, made));
  await press("Make a key");
  unmount();
  act(() => setToken("the-next"));
  await act(async () => answer("late-key"));
  expect(showNotice).not.toHaveBeenCalled();
});

it("copies nothing that was asked for before they chose another one, and says nothing", async () => {
  const put = vi.fn(async () => {});
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: put } });
  let answer = (_: string) => {};
  const did: unknown[] = [];
  function Copies({ of }: { of: string }) {
    const copy = useCopies(of);
    return <button onClick={() => void copy(new Promise<string>((done) => (answer = done))).then((d) => did.push(d))}>Copy</button>;
  }
  const { rerender } = render(<Copies of="production" />);
  await press("Copy");
  rerender(<Copies of="staging" />);
  await act(async () => answer("production's"));
  expect(put).not.toHaveBeenCalled();
  await press("Copy");
  await act(async () => answer("staging's"));
  expect(put).toHaveBeenCalledExactlyOnceWith("staging's");
  expect(did).toEqual([false, true]);
});

it.each([
  ["its popup closed, and says so", true, 1],
  ["the page was left, and says nothing", false, 0],
])("copies nothing when %s", async (_, on, times) => {
  vi.mocked(showNotice).mockClear();
  const put = vi.fn(async () => {});
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: put } });
  let answer = (_: string) => {};
  function Copy() {
    const copy = useCopies();
    return <button onClick={() => void copy(new Promise<string>((done) => (answer = done)))}>Copy</button>;
  }
  const look = new Look(true);
  const { rerender } = render(<Looking value={look}><Copy /></Looking>);
  await press("Copy");
  rerender(<Looking value={look} />);
  look.set(on);
  await act(async () => answer("a value"));
  expect(put).not.toHaveBeenCalled();
  expect(showNotice).toHaveBeenCalledTimes(times);
});

it("closes what's open over a page when somebody leaves it", async () => {
  const look = new Look(true);
  render(
    <Looking value={look}>
      <Popover>
        <PopoverTrigger>Connect</PopoverTrigger>
        <PopoverPopup>The address</PopoverPopup>
      </Popover>
    </Looking>,
  );
  await press("Connect");
  expect(screen.getByText("The address")).toBeVisible();
  await act(async () => (look.set(false), look.set(true)));
  expect(screen.queryByText("The address")).toBeNull();
});
