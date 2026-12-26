import { onStoppedDrawing } from "@roll/brand";
import { render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { CrewLand } from "./marketing/crew";
import { BoardField } from "./workspace/board-field";

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

/** Canvases that draw, but throw when asked for a pattern (as Safari's can). Answers the paths filled on them. */
function withoutPatterns() {
  const filled: { dots?: number }[] = [];
  const ctx: Record<string, unknown> = {
    createPattern: () => {
      throw new DOMException("The object is in an invalid state.", "InvalidStateError");
    },
    createImageData: (w: number, h: number) => ({ data: new Uint8ClampedArray(w * h * 4) }),
    getImageData: () => ({ data: [0, 0, 0, 255] }),
    fill: (path = {}) => filled.push(path),
  };
  const context = new Proxy(ctx, { get: (of, name) => of[String(name)] ?? (() => {}), set: () => true });
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(context as never);
  vi.spyOn(Element.prototype, "getBoundingClientRect").mockReturnValue({ left: 0, top: 0, width: 320, height: 240 } as DOMRect);
  vi.spyOn(console, "error").mockImplementation(() => {});
  return filled;
}

it("a drawing the browser refuses leaves the page as it is, with the still in its place, and says so once", () => {
  withoutPatterns();
  const said = vi.fn();
  onStoppedDrawing(said);
  const { container } = render(
    <>
      <h1>Sign in to roll</h1>
      <CrewLand state="idle" className="" />
      <CrewLand state="idle" className="" />
    </>,
  );
  expect(screen.getByRole("heading", { name: "Sign in to roll" })).toBeVisible();
  expect(container.querySelectorAll(".stage-land")).toHaveLength(2);
  expect(said).toHaveBeenCalledTimes(1);
  expect(said.mock.calls[0][0]).toMatchObject({ name: "InvalidStateError" });
});

it("a project's canvas draws its dots one by one where it can't have them as a pattern", async () => {
  const filled = withoutPatterns();
  vi.stubGlobal("DOMMatrix", class {});
  vi.stubGlobal(
    "Path2D",
    class {
      dots = 0;
      moveTo() {}
      arc() {
        this.dots++;
      }
    },
  );
  const board = document.createElement("div");
  const field = new BoardField(board.appendChild(document.createElement("canvas")), board);
  await waitFor(() => expect(Math.max(0, ...filled.map((p) => p.dots ?? 0))).toBeGreaterThan(50));
  field.destroy();
});
