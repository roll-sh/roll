import { fireEvent, render } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { ROLL_API } from "@/lib/roll-api";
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

/** A picture of the repo's own that the server couldn't send just then is asked for once more, and no other is. */
it("a README's own picture that didn't load is asked for once more", () => {
  vi.useFakeTimers();
  const own = `${ROLL_API}/v1/code/repos/ada/web/blob/main/logo.png`;
  const html = `<p><img alt="ours" src="${own}"><img alt="theirs" src="https://example.com/a.png"></p>`;
  const { getByAltText } = render(<Readme doc={{ path: "README.md", html } as never} />);
  const asked = [getByAltText("ours"), getByAltText("theirs")].map((img) => vi.spyOn(img, "setAttribute"));
  for (let n = 0; n < 2; n++) {
    fireEvent.error(getByAltText("ours"));
    fireEvent.error(getByAltText("theirs"));
    vi.runAllTimers();
  }
  expect(asked[0]!.mock.calls).toEqual([["src", own]]);
  expect(asked[1]).not.toHaveBeenCalled();
  vi.useRealTimers();
});
