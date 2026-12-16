import { render, screen, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { expect, it, vi } from "vitest";
import { previewsApi, type Preview } from "@/lib/previews-api";
import type { WorkspaceState } from "@/lib/workspace-store";
import { YourPreviews } from "./your-previews";

vi.mock("@/lib/previews-api", async (orig) => {
  const real = await orig<typeof import("@/lib/previews-api")>();
  return { ...real, previewsApi: { ...real.previewsApi, list: vi.fn(), errorCount: vi.fn(() => Promise.resolve({ count: 0, minutes: 60 })) } };
});
vi.mock("@/lib/workspace-store", async (orig) => ({
  ...(await orig<typeof import("@/lib/workspace-store")>()),
  useWorkspace: () => ({ projects: [{ id: "prj_shop", name: "shop" }, { id: "prj_docs", name: "docs" }] }) as unknown as WorkspaceState,
}));
vi.mock("../app-shell", () => ({ AppShell: ({ children }: { children: ReactNode }) => <main>{children}</main> }));

const T = Date.now();
const preview = (id: string, project: string, title: string): Preview =>
  ({
    id,
    project,
    slug: id,
    repo: "acme/web",
    change: `chg_${id}`,
    number: 1,
    github_pr: null,
    branch: "feat",
    title,
    head: "a1b2c3",
    trusted: true,
    desired: "active",
    state: "ready",
    error: null,
    services: [],
    resources: [],
    cost: { sleeping_usd_month: 0, active_usd_hour: 0, month_to_date_usd: 0, bytes: 0 },
    last_active_at: T,
    created_by: "ada",
    created_at: T,
    updated_at: T,
  }) as unknown as Preview;

/** "Your previews" asks for the caller's own (`by=me`) and lists them newest first, as rolld
 * answers, each row naming its project. */
it("lists your previews across projects, each with its project", async () => {
  vi.mocked(previewsApi.list).mockResolvedValue([preview("pv_new", "prj_docs", "Docs search"), preview("pv_old", "prj_shop", "Checkout redesign")]);
  render(<YourPreviews />);
  const rows = within(await screen.findByRole("list", { name: "Your previews" })).getAllByRole("listitem");
  expect(previewsApi.list).toHaveBeenCalledWith({ by: "me" });
  expect(rows.map((r) => [within(r).getByText(/Docs search|Checkout redesign/).textContent, within(r).getByTitle(/^In /).textContent])).toEqual([
    ["Docs search", "docs"],
    ["Checkout redesign", "shop"],
  ]);
});

/** "Waiting on you" asks for what waits on the caller (`for=me`) and each row says why: a review
 * asked of them, notes assigned to them, notes that mention them. */
it("lists what waits on you, each row saying why", async () => {
  vi.mocked(previewsApi.list).mockResolvedValue([
    { ...preview("pv_r", "prj_docs", "Docs search"), waiting: { review: true, assigned: 0, mentions: 0 } },
    { ...preview("pv_n", "prj_shop", "Checkout redesign"), waiting: { review: false, assigned: 2, mentions: 1 } },
  ]);
  render(<YourPreviews waiting />);
  const rows = within(await screen.findByRole("list", { name: "Waiting on you" })).getAllByRole("listitem");
  expect(previewsApi.list).toHaveBeenLastCalledWith({ for: "me" });
  expect(within(rows[0]).getByText("review asked")).toBeTruthy();
  expect(within(rows[0]).queryByText(/assigned|mention/)).toBeNull();
  expect(rows[1].textContent).toContain("2 assigned");
  expect(rows[1].textContent).toContain("1 mention");
  expect(within(rows[1]).queryByText("review asked")).toBeNull();
});
