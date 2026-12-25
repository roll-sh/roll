import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { looks, NoAnswer } from "@/lib/in-time";
import { Here, type Address } from "./address";
import { AddButton, AddLine, Amount, Choice, Folded, Line, Pick, Setting, SettingsPage, TextField, useKept } from "./settings";
import { Chips, Fold } from "./values";

it("sends a form only by its own button, whatever else is pressed in it", () => {
  const sent = vi.fn((e: { preventDefault: () => void }) => e.preventDefault());
  const pick = vi.fn();
  render(
    <form onSubmit={sent}>
      <Choice label="Keeps" value="time" options={[["time", "Everything"], ["key", "The newest"]]} onChange={pick} />
      <Pick label="Size" value="s" options={[["s", "Small"], ["l", "Large"]]} onChange={() => {}} />
      <Folded title="More">Inside</Folded>
      <Fold title="Notes">Written</Fold>
      <Chips label="Where" of={[{ slug: "dev", name: "Development" }]} on={[]} set={() => {}} />
      <Line label="Take api off" remove={() => {}}>
        api
      </Line>
      <AddButton onClick={() => {}}>Add one</AddButton>
      <button>Make it</button>
    </form>,
  );
  for (const button of screen.getAllByRole("button").concat(screen.getAllByRole("radio"))) if (button.textContent !== "Make it") fireEvent.click(button);
  expect(sent).not.toHaveBeenCalled();
  // They did what they're for.
  expect(pick).toHaveBeenCalledWith("key");
  expect(screen.getByText("Inside")).toBeInTheDocument();
  fireEvent.click(screen.getByText("Make it"));
  expect(sent).toHaveBeenCalledOnce();
});

it("puts no text over one that somebody else saved while it was typed, before that's said", () => {
  const save = vi.fn();
  const field = () => screen.getByRole<HTMLInputElement>("textbox", { name: "Name" });
  const { rerender } = render(<TextField name="Name" value="shop" save={save} words />);
  fireEvent.change(field(), { target: { value: "store" } });
  rerender(<TextField name="Name" value="market" save={save} words />);
  expect(screen.getByRole("status")).toHaveTextContent("Somebody else made this “market” while you were typing.");
  fireEvent.blur(field());
  expect(save).not.toHaveBeenCalled();
  expect(field().value).toBe("store");
  fireEvent.click(screen.getByRole("button", { name: "Take theirs" }));
  expect(field().value).toBe("market");
  // Typed after theirs was there: nothing to ask about.
  fireEvent.change(field(), { target: { value: "store" } });
  fireEvent.blur(field());
  expect(save).toHaveBeenCalledExactlyOnceWith("store");
});

it("asks what a limit means where that isn't certain, and saves or sends nothing until it's answered", () => {
  const save = vi.fn();
  const sent = vi.fn((e: { preventDefault: () => void }) => e.preventDefault());
  render(
    <form onSubmit={sent}>
      <Amount label="Stop at" value={250} unit="$" onChange={save} />
      <button>Make it</button>
    </form>,
  );
  const field = screen.getByLabelText<HTMLInputElement>("Stop at");
  const type = (value: string) => {
    fireEvent.input(field, { target: { value } });
    fireEvent.blur(field);
  };
  type("1.000");
  expect(screen.getByRole("alert")).toHaveTextContent("Did you mean $1,000 or $1?");
  fireEvent.click(screen.getByText("Make it"));
  expect([field.value, save.mock.calls, sent.mock.calls]).toEqual(["1.000", [], []]);
  fireEvent.click(screen.getByRole("button", { name: "$1,000" }));
  expect(save).toHaveBeenLastCalledWith(1000);
  expect(screen.queryByRole("alert")).toBeNull();
  // Neither is a letter or a nothing taken for a number.
  for (const odd of ["1k", "0"]) type(odd);
  expect(screen.getByRole("alert")).toHaveTextContent('It has to be more than 0. Empty is "No limit"');
  expect(save).toHaveBeenCalledOnce();
  type("");
  expect(save).toHaveBeenLastCalledWith(null);
});

it("gives a refused name back to be changed", async () => {
  const send = vi.fn(async (name: string) => {
    if (name === "taken") throw new Error("another one has that name");
  });
  function Names() {
    const { save } = useKept();
    return (
      <AddLine hint="Its name" check={(v) => (v === "api" ? "It's here already" : undefined)} add={(v) => void save(() => send(v))}>
        Add one
      </AddLine>
    );
  }
  render(<Names />);
  const field = () => screen.getByRole<HTMLInputElement>("textbox");
  const add = async (name: string) => {
    fireEvent.change(field(), { target: { value: name } });
    screen.getByRole("button", { name: "Add" }).focus();
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Add" })));
  };
  fireEvent.click(screen.getByText("Add one"));
  await add("api");
  expect(field()).toHaveFocus();
  expect(field()).toHaveAccessibleDescription("It's here already");
  await add("taken");
  expect(field()).toHaveFocus();
  expect([field().value, field().getAttribute("aria-invalid")]).toEqual(["taken", "true"]);
  expect(field()).toHaveAccessibleDescription("Not saved. Another one has that name.");
  await add("worker");
  expect(send.mock.calls).toEqual([["taken"], ["worker"]]);
  expect(screen.getByText("Add one")).toHaveFocus();
});

afterEach(() => vi.unstubAllGlobals());

it("says that a slow change still goes on, and never offers it again when its answer is lost", async () => {
  vi.useFakeTimers();
  const send = vi.fn(() => new Promise((_, lose) => setTimeout(lose, 23_000, new NoAnswer())));
  const look = vi.fn();
  looks.add(look);
  Element.prototype.scrollTo = () => {};
  function Page() {
    const kept = useKept();
    return <SettingsPage kept={kept} sections={[{ id: "size", title: "Size", children: <button onClick={() => void kept.save(send)}>Larger</button> }]} />;
  }
  render(
    <Here value={{ address: { came: true, href: () => "/p", visit: () => {} } as unknown as Address, search: "" }}>
      <Page />
    </Here>,
  );
  fireEvent.click(screen.getByText("Larger"));
  await act(() => vi.advanceTimersByTimeAsync(14_000));
  expect(screen.queryByRole("status")).toBeNull();
  await act(() => vi.advanceTimersByTimeAsync(6_000));
  expect(screen.getByRole("status")).toHaveTextContent("Still saving, 20 s");
  await act(() => vi.advanceTimersByTimeAsync(4_000));
  expect(screen.getByRole("alert")).toHaveTextContent("The answer didn't come back. It may have gone through.");
  expect(screen.queryByRole("button", { name: "Try again" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Look again" }));
  expect(look).toHaveBeenCalledOnce();
  expect(send).toHaveBeenCalledOnce();
  looks.delete(look);
  vi.useRealTimers();
});

it("marks the section a link names or somebody uses, and keeps its place while the rest loads, until they move the page", () => {
  const sections = ["size", "rules", "about"];
  const height: Record<string, number> = { size: 300, rules: 100, about: 200 };
  let measured = () => {};
  vi.stubGlobal(
    "ResizeObserver",
    class {
      constructor(run: () => void) {
        measured = run;
      }
      observe() {}
      disconnect() {}
    },
  );
  const px = (name: string, get: (el: HTMLElement) => number) => vi.spyOn(HTMLElement.prototype, name as "offsetTop", "get").mockImplementation(function (this: HTMLElement) { return get(this); });
  const above = (id: string) => sections.slice(0, sections.indexOf(id)).reduce((sum, s) => sum + height[s], 0);
  px("offsetTop", (el) => above(el.dataset.section ?? "size"));
  px("offsetHeight", (el) => height[el.dataset.section ?? ""] ?? 0);
  vi.spyOn(Element.prototype, "scrollHeight", "get").mockImplementation(() => above("about") + height.about);
  vi.spyOn(Element.prototype, "clientHeight", "get").mockReturnValue(400);
  Element.prototype.scrollTo = function (this: Element, to: ScrollToOptions) {
    this.scrollTop = to.top!;
    fireEvent.scroll(this);
  } as Element["scrollTo"];

  const Page = () => <SettingsPage sections={sections.map((id) => ({ id, title: id, children: <input aria-label={"In " + id} /> }))} kept={useKept()} />;
  const address = { path: "/p", came: true, href: () => "/p", visit: () => {} } as unknown as Address;
  const { container } = render(<Here value={{ address, search: "?card=queue:q&place=settings&item=rules" }}><Page /></Here>);
  const page = container.querySelector<HTMLElement>(".ls")!;
  const marked = () => container.querySelector("[aria-current]")!.textContent;
  /** More of a section comes. A browser keeps what's read in its place by moving the page, unless it's told not to. */
  const comes = (id: string, by: number) =>
    act(() => {
      height[id] += by;
      if (id === "size" && page.scrollTop && page.style.overflowAnchor !== "none") {
        page.scrollTop += by;
        fireEvent.scroll(page);
      }
      page.dispatchEvent(new Event("scrollend"));
      measured();
    });

  const stands = () => [page.scrollTop, marked()];

  // As far as the page goes, and all the way once there's more of it.
  expect(stands()).toEqual([200, "rules"]);
  comes("size", 200);
  expect(stands()).toEqual([400, "rules"]);
  comes("about", 300);
  expect(stands()).toEqual([476, "rules"]);

  // A key anywhere, and it's theirs: the browser keeps it steady from here, and what's marked stays while nothing moves.
  fireEvent.keyDown(document.body, { key: "Shift" });
  comes("size", 100);
  expect(stands()).toEqual([576, "rules"]);
  page.scrollTop = 800;
  fireEvent.scroll(page);
  comes("size", 100);
  expect(stands()).toEqual([900, "about"]);

  // Another one picked is held the same way, and a wheel lets go of it.
  fireEvent.click(screen.getByRole("button", { name: "rules" }));
  comes("size", 50);
  expect(stands()).toEqual([726, "rules"]);
  fireEvent.wheel(page);
  page.scrollTop = 0;
  fireEvent.scroll(page);
  comes("size", 50);
  expect(stands()).toEqual([0, "size"]);

  // The one they go into is marked, also when the browser moves the page to show it, and left by scrolling on.
  const moved = (to: number) => {
    page.scrollTop = to;
    fireEvent.scroll(page);
    return stands();
  };
  fireEvent.focus(screen.getByLabelText("In rules"));
  expect(moved(820)).toEqual([820, "rules"]);
  fireEvent.wheel(page);
  expect(moved(830)).toEqual([830, "rules"]);
  expect(moved(1000)).toEqual([1000, "about"]);
});

it("leads a link to one row, or to its section where there's no such row, and presses nothing in it", () => {
  const pressed = vi.fn();
  const Page = ({ may }: { may: boolean }) => (
    <SettingsPage
      kept={useKept()}
      sections={[
        { id: "size", title: "Size", children: <button>Bigger</button> },
        { id: "who", title: "Who can use it", children: may && <Setting id="password" name="Password" control={<button onClick={pressed}>New password</button>} /> },
      ]}
    />
  );
  const address = { path: "/p", came: true, href: () => "/p", visit: () => {} } as unknown as Address;
  const at = (may: boolean) => <Here value={{ address, search: "?card=redis:r&place=settings&item=who.password" }}><Page may={may} /></Here>;
  const { container, unmount } = render(at(true));
  const marked = () => container.querySelector("[aria-current]")!.textContent;
  expect(marked()).toBe("Who can use it");
  expect(screen.getByRole("button", { name: "New password" })).toHaveFocus();
  expect(pressed).not.toHaveBeenCalled();
  unmount();
  const other = render(at(false));
  expect(other.container.querySelector("[aria-current]")).toHaveTextContent("Who can use it");
  expect(document.body).toHaveFocus();
});
