import { act, fireEvent, render, screen } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { Hero } from "./hero";

/** A canvas that measures letters by how many there are, and draws nothing. */
const context = new Proxy({} as Record<string | symbol, unknown>, {
  get: (own, key) => (key in own ? own[key] : key === "measureText" ? (text: string) => ({ width: text.length * 8 }) : () => {}),
});

test("the queue gives a broken change back to its bot, and without it the same change breaks main", async () => {
  // jsdom lays nothing out and shows nothing, so the page is told it's a wide one on screen.
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(context as never);
  vi.spyOn(Element.prototype, "clientWidth", "get").mockReturnValue(1280);
  vi.spyOn(Element.prototype, "clientHeight", "get").mockReturnValue(900);
  vi.stubGlobal("IntersectionObserver", class {
    constructor(private readonly seen: IntersectionObserverCallback) {}
    observe(target: Element) {
      this.seen([{ target, isIntersecting: true } as IntersectionObserverEntry], this as never);
    }
    unobserve() {}
    disconnect() {}
  });
  let frame: FrameRequestCallback | null = null;
  vi.stubGlobal("requestAnimationFrame", (f: FrameRequestCallback) => ((frame = f), 1));

  render(<Hero />);
  await act(async () => {});
  const ground = document.querySelector(".cd-ground")!;
  let now = performance.now();
  /** Lets the page run until `done`, a minute of its time at most. */
  const until = async (done: () => boolean, each = () => {}) => {
    for (let i = 0; i < 60 * 25 && !done(); i++)
      await act(async () => {
        each();
        frame?.((now += 40));
      });
    expect(done()).toBe(true);
  };
  const says = (text: RegExp) => () => text.test(ground.textContent!);

  await until(says(/’s change breaks the tests\. It goes back to/));
  await until(says(/Nobody waits for the fix/), () => expect(ground).not.toHaveAttribute("data-red"));
  await until(says(/fixed it and pushes again/));

  const button = screen.getByRole("button", { name: "Land them yourself" });
  fireEvent.click(button);
  await until(() => ground.hasAttribute("data-red"), () => fireEvent.keyDown(button, { key: " " }));
  expect(ground).toHaveTextContent(/’s change was broken, and now main is too/);

  fireEvent.click(screen.getByRole("button", { name: "Let the queue do it" }));
  expect(ground).not.toHaveAttribute("data-red");
  await until(says(/push at the same time/));
});
