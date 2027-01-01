import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { appsApi, type SpendLimits, type UsageRow } from "@/lib/apps-api";
import { forgetKnown } from "@/lib/known";
import type { WorkspaceProject } from "@/lib/workspace-api";
import type { Address } from "../../resource/address";
import { useKept } from "../../resource/settings";
import { costsOf, Spending } from "./spending";

const answers = vi.hoisted(() => ({ limits: {} as unknown, ends: null as number | null }));
vi.mock("@/lib/roll-api", async (orig) => ({
  ...(await orig<typeof import("@/lib/roll-api")>()),
  call: async (_: string, path: string) => (path.endsWith("/limits") ? answers.limits : path.endsWith("/notifications") ? [] : { month: "2026-12", total_usd: 11.82, projected_usd: path.includes("?month=") ? null : answers.ends, rows: [] }),
}));
vi.mock("@/lib/workspace-store", async (orig) => ({ ...(await orig<typeof import("@/lib/workspace-store")>()), refreshInventory: vi.fn() }));
vi.mock("@/lib/apps-api", async (orig) => {
  const real = await orig<typeof import("@/lib/apps-api")>();
  return { ...real, appsApi: { ...real.appsApi, setLimits: vi.fn() } };
});

const row = (service: string | null, name: string | null, usd: number, more: Partial<UsageRow>): UsageRow => ({ service, name, environment: null, usd, cpu_seconds: 0, gb_seconds: 0, requests: 0, egress_bytes: 0, build_seconds: 0, ...more });
function Section({ may = true, since = Date.now() }: { may?: boolean; since?: number }) {
  return <Spending project={{ id: "prj", name: "shop", created_at: since, resources: [] } as unknown as WorkspaceProject} may={may} kept={useKept()} address={{} as Address} />;
}
const field = (name: string) => screen.findByRole<HTMLInputElement>("textbox", { name: `${name}, in dollars` });
const type = async (name: string, value: string) => {
  const input = await field(name);
  input.focus();
  fireEvent.input(input, { target: { value } });
  fireEvent.blur(input);
};
beforeEach(() => {
  forgetKnown();
  vi.clearAllMocks();
  answers.limits = { alert_usd: 5, hard_usd: 50, month_usd: 11.82, capped: false, account: null } satisfies SpendLimits;
  answers.ends = null;
  vi.mocked(appsApi.setLimits).mockImplementation(async (_, to) => ({ ...to, month_usd: 11.82, capped: false, account: null }));
});

it("adds up what each app cost, the most costly first", () => {
  expect(
    costsOf([
      row("a", "web", 3, { environment: "production" }),
      row(null, null, 2, { deleted: true }),
      row("b", "api", 2.5, { environment: "production" }),
      row("b", "api", 1, { previews: true }),
      row("c", "idle", 0, { environment: "production" }),
    ]).map((c) => [c.name, c.usd, c.parts.join(", ")]),
  ).toEqual([
    ["api", 3.5, "Production $2.50, Previews $1.00"],
    ["web", 3, "Production"],
    ["Deleted apps", 2, ""],
  ]);
});

it("asks before a limit that's reached already, since that stops the apps", async () => {
  render(<Section />);
  await type("Stop at", "8");
  fireEvent.click(await screen.findByRole("button", { name: "Cancel" }));
  expect((await field("Stop at")).value).toBe("50");
  expect(appsApi.setLimits).not.toHaveBeenCalled();
  await type("Stop at", "8");
  fireEvent.click(await screen.findByRole("button", { name: "Stop its apps" }));
  await waitFor(() => expect(appsApi.setLimits).toHaveBeenCalledWith("prj", { alert_usd: 5, hard_usd: 8 }));
});

it("saves an amount at once with the other as it is, and not one that's never reached", async () => {
  render(<Section />);
  await type("Tell people at", "60");
  expect(await screen.findByText("That's more than the $50 it stops at.")).toBeTruthy();
  expect(appsApi.setLimits).not.toHaveBeenCalled();
  // Somebody else changed the other one since it was read here.
  answers.limits = { alert_usd: 5, hard_usd: 70, month_usd: 11.82, capped: false, account: null } satisfies SpendLimits;
  await type("Tell people at", "");
  await waitFor(() => expect(appsApi.setLimits).toHaveBeenCalledWith("prj", { alert_usd: null, hard_usd: 70 }));
});

it("says where the month ends only while its apps run", async () => {
  answers.ends = 15.27;
  const { unmount } = render(<Section />);
  expect(await screen.findByText("About $15.27 by the end of the month.")).toBeTruthy();
  unmount();
  forgetKnown();
  answers.limits = { alert_usd: 5, hard_usd: 11, month_usd: 11.82, capped: true, account: null } satisfies SpendLimits;
  render(<Section />);
  await screen.findByText(/^Its apps are stopped/);
  expect(await screen.findByText("$11.82")).toBeTruthy();
  expect(screen.queryByText(/by the end of the month/)).toBeNull();
});

it("has what's set for this month only under this month", async () => {
  render(<Section since={Date.now() - 100 * 86_400_000} />);
  await field("Stop at");
  fireEvent.click(screen.getByRole("button", { name: "The month before" }));
  expect(screen.queryByText("Stop at")).toBeNull();
  expect(screen.queryByText("Tell people at")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "The month after" }));
  expect((await field("Stop at")).value).toBe("50");
});

it("shows whoever may only look what's set, without a field", async () => {
  render(<Section may={false} />);
  expect(await screen.findByText("$50")).toBeTruthy();
  expect(screen.queryByRole("textbox")).toBeNull();
});

it("says what the account's apps have together, and that it's used up", async () => {
  answers.limits = { alert_usd: null, hard_usd: null, month_usd: 11.82, capped: false, account: { limit_usd: 20, month_usd: 14.5, capped: false } } satisfies SpendLimits;
  const { unmount } = render(<Section />);
  expect(await screen.findByText(/^One person's apps, and those of the Free organisations they made, have \$20 a month together/)).toBeTruthy();
  expect(screen.getByText("$14.50")).toBeTruthy();
  unmount();
  forgetKnown();
  answers.limits = { alert_usd: null, hard_usd: null, month_usd: 11.82, capped: false, account: { limit_usd: 20, month_usd: 20.01, capped: true } } satisfies SpendLimits;
  render(<Section />);
  expect(await screen.findByText(/^Its apps are stopped: this account's projects used all of the \$20/)).toBeTruthy();
});
