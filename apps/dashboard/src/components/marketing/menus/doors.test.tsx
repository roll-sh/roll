import { fireEvent, render, screen } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { MarkStateProvider } from "@/components/mark-state";
import { PRODUCTS, productHref } from "@/lib/marketing";
import { MarketingHeader } from "../chrome";

vi.mock("@/lib/own-stars-server", () => ({ loadOwnStars: async () => ({ roll: null, github: null }) }));

test("the menu and the phone's sheet have every product, and the keyboard opens the menu and gets its focus back", () => {
  render(<MarkStateProvider><MarketingHeader /></MarkStateProvider>);
  for (const place of ["nav-products", "nav-sheet"]) {
    const there = Array.from(document.getElementById(place)!.querySelectorAll("a"), (a) => a.getAttribute("href"));
    expect(PRODUCTS.map((p) => productHref(p.slug)).filter((href) => !there.includes(href))).toEqual([]);
  }
  const products = screen.getByRole("button", { name: "Products" });
  fireEvent.keyDown(products, { key: "ArrowDown" });
  expect(products).toHaveAttribute("aria-expanded", "true");
  products.focus();
  fireEvent.keyDown(products, { key: "Escape" });
  expect(products).toHaveAttribute("aria-expanded", "false");
  expect(products).toHaveFocus();
});
