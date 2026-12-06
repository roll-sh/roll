import { fireEvent, render } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { Readme } from "./sections";

/** A README's own `[Install](#install)` goes to its heading, which the API renders as
 * `user-content-install`, and the address says `#install`, as on GitHub. */
it("a README's in-page link scrolls to its heading", () => {
  const scrolled = vi.fn();
  Element.prototype.scrollIntoView = scrolled;
  const html = '<p><a href="#install">Install</a></p><h2 id="user-content-install">Install</h2>';
  const { getByRole } = render(<Readme doc={{ path: "README.md", html } as never} />);
  fireEvent.click(getByRole("link", { name: "Install" }));
  expect(window.location.hash).toBe("#install");
  expect(scrolled).toHaveBeenCalledTimes(1);
  expect(scrolled.mock.contexts[0]).toBe(getByRole("heading", { name: "Install" }));
});
