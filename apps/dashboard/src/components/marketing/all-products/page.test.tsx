import { fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { PRODUCTS, productBySlug, productHref } from "@/lib/marketing";
import { everythingOnScreen } from "../plain/on-screen";
import { EXAMPLES, FOR, productFor, SAID } from "./need";
import { Needs } from "./needs";
import { Shelves } from "./shelves";

beforeEach(everythingOnScreen);
afterEach(() => vi.unstubAllGlobals());

test("every product is on a shelf, the ones customers can't have yet say so, and a finger's first tap is a look", () => {
  render(<Shelves />);
  for (const p of PRODUCTS) {
    const link = screen.getByRole("link", { name: new RegExp(`^${p.name}`) });
    expect(link).toHaveAttribute("href", productHref(p.slug));
    expect(within(link).queryByText("not yet") !== null).toBe(!!p.status);
  }
  const redis = screen.getByRole("link", { name: /^Redis/ });
  const tap = () => {
    fireEvent.pointerDown(redis, { pointerType: "touch" });
    return fireEvent.click(redis);
  };
  expect(tap()).toBe(false);
  expect(screen.getByRole("link", { name: /Open$/ })).toHaveAttribute("href", productHref("redis"));
});

test("a need finds its product in anybody's words", async () => {
  const needs: Record<string, string> = {
    "somewhere to keep files": "storage", "run my code": "apps", "do this every morning": "tasks", "a databse for my shop": "postgres", "kafka": "streams",
    "elasticsearch": "search", "my agents while I sleep": "agents", "stop sending passwords around": "secrets", "try it before it goes live": "previews",
  };
  for (const [need, slug] of Object.entries(needs)) expect([need, productFor(need)]).toEqual([need, slug]);
  for (const need of EXAMPLES) expect(productFor(need)).not.toBeNull();
  for (const p of PRODUCTS) expect([p.slug, productFor(FOR[p.slug]), productFor(p.name)]).toEqual([p.slug, p.slug, p.slug]);
  expect(SAID.flat().flatMap((s) => (typeof s === "string" ? [] : [s.slug])).sort()).toEqual(PRODUCTS.map((p) => p.slug).sort());

  render(<Needs />);
  const box = screen.getByRole("textbox", { name: "I need" });
  fireEvent.change(box, { target: { value: "a place for photos" } });
  expect(screen.getByRole("status")).toHaveTextContent(productBySlug("storage")!.what);
  fireEvent.change(box, { target: { value: "a sandwich" } });
  expect(await screen.findByText(/nothing for that/)).toBeVisible();
});
