import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";

const went = vi.hoisted(() => vi.fn());
vi.mock("@tanstack/react-router", async (real) => ({ ...(await real<object>()), useNavigate: () => went }));
const { codeApi } = await import("@/lib/code-api");
const { SearchBox } = await import("./search-box");

it("finds files and code from one field, opens what's picked with Enter, and leads to every match", async () => {
  vi.spyOn(codeApi, "paths").mockResolvedValue({ changeset: "cs_1", paths: ["Cargo.toml", "src/cart.ts", "src/orders.ts", "README.md"], truncated: false });
  const search = vi.spyOn(codeApi, "search").mockResolvedValue({ matches: [{ path: "src/orders.ts", line: 12, text: "  const cart = load();" }], files_scanned: 3, truncated: false, head: "cs_1", rev: "cs_1" });
  const close = vi.fn();
  render(<SearchBox repo="acme/shop" rev="fix/cart" branch="main" at={null} onClose={close} />);
  expect(await screen.findByRole("option", { name: "README.md" })).toBeInTheDocument();

  const field = screen.getByRole("combobox");
  fireEvent.change(field, { target: { value: "cart" } });
  const line = await screen.findByRole("option", { name: "const cart = load();, src/orders.ts line 12" });
  // At the branch somebody is on, not the default one.
  expect(search).toHaveBeenCalledWith("acme/shop", expect.objectContaining({ q: "cart", rev: "fix/cart" }));
  // Its letters are in this one too, but not the word.
  expect(screen.queryByRole("option", { name: "Cargo.toml" })).toBeNull();
  expect(screen.getByRole("option", { name: "src/cart.ts" })).toHaveAttribute("aria-selected", "true");

  fireEvent.keyDown(field, { key: "ArrowDown" });
  expect(line).toHaveAttribute("aria-selected", "true");
  fireEvent.keyDown(field, { key: "Enter" });
  expect(close).toHaveBeenCalledOnce();
  expect(went).toHaveBeenLastCalledWith({ href: "/acme/shop/blob/cs_1/src/orders.ts#L12" });

  fireEvent.click(screen.getByRole("option", { name: "Every match in the code" }));
  expect(went).toHaveBeenLastCalledWith({ href: "/acme/shop/search?q=cart&rev=fix%2Fcart" });
});
