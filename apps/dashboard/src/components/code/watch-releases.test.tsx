import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";

vi.mock("@/lib/code-token", async (orig) => ({ ...(await orig()), getToken: () => "rlc_test" }));
const { WatchReleases } = await import("./watch-releases");

afterEach(() => vi.restoreAllMocks());

/** Watch releases (GitHub's Watch → Releases): read, then turned on from the Releases page. */
it("watches a repo's releases", async () => {
  const fetched = vi.spyOn(globalThis, "fetch").mockImplementation(async (_url, init) => (init?.method === "PUT" ? new Response(null, { status: 204 }) : Response.json({ watching: false })));
  render(<WatchReleases repo="acme/web" />);
  fireEvent.click(await screen.findByRole("button", { name: "Watch releases" }));
  expect(screen.getByRole("button", { name: "Unwatch releases" })).toHaveAttribute("aria-pressed", "true");
  await vi.waitFor(() => expect(fetched.mock.calls.some(([url, init]) => init?.method === "PUT" && String(url).endsWith("/v1/code/repos/acme/web/releases/watch"))).toBe(true));
});
