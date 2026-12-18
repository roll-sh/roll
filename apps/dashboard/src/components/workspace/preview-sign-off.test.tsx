import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useState } from "react";
import { expect, it, vi } from "vitest";
import { previewsApi, type Preview } from "@/lib/previews-api";
import { SignOff } from "./preview-sign-off";

vi.mock("@/lib/previews-api", async (orig) => {
  const real = await orig<typeof import("@/lib/previews-api")>();
  return { ...real, previewsApi: { ...real.previewsApi, signOff: vi.fn() } };
});
vi.mock("@/lib/accounts-session", async (orig) => ({
  ...(await orig<typeof import("@/lib/accounts-session")>()),
  useSession: () => ({ status: "signed_in", user: { id: "usr_ada", handle: "Ada" } }),
}));

const preview = (ada: { at?: number }, state: "waiting" | "signed"): Preview =>
  ({
    id: "pv_1",
    change: "chg_1",
    head: "cs_1",
    sign_off: { state, required: true, head: "cs_1", people: [{ name: "ada", ...ada }, { name: "bob" }, { name: "carol", not_asked: "author" }] },
  }) as unknown as Preview;

function Sheet({ first }: { first: Preview }) {
  const [p, setP] = useState(first);
  return <SignOff p={p} onChange={setP} />;
}

/** The sheet says who is asked to sign off and who has, and gives the signed-in person "Sign off"
 * while they're one of those still asked: it signs off at the head shown, and goes once they have. */
it("lets someone asked sign off at the push shown, and lists who has", async () => {
  vi.mocked(previewsApi.signOff).mockResolvedValue(preview({ at: 5 }, "waiting"));
  render(<Sheet first={preview({}, "waiting")} />);
  expect(screen.getByText("Waiting for 2 of 2 to sign off at this push. It can't land meanwhile.")).toBeTruthy();
  expect(screen.getByText("its author, not asked")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Sign off" }));
  expect(previewsApi.signOff).toHaveBeenCalledWith("pv_1", "cs_1");
  await waitFor(() => expect(screen.getByText("signed off")).toBeTruthy());
  expect(screen.queryByRole("button", { name: "Sign off" })).toBeNull();
  expect(screen.getByText("Waiting for 1 of 2 to sign off at this push. It can't land meanwhile.")).toBeTruthy();
});
