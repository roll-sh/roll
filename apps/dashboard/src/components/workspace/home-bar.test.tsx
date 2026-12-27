import { act, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { Org } from "@/lib/orgs-api";
import { resetOrgs, setScope } from "@/lib/org-scope";
import { HomeCrumb } from "./home-bar";

vi.mock("@/lib/orgs-api", async (orig) => ({ ...(await orig<typeof import("@/lib/orgs-api")>()), orgsApi: { list: () => Promise.resolve([{ id: "org_acme", name: "acme" }] as Org[]) } }));
afterEach(() => {
  resetOrgs();
  window.history.replaceState(null, "", "/");
});

it("Explore is on a person's own Home, and an org's hasn't got it", async () => {
  window.history.replaceState(null, "", "/dashboard/explore");
  render(<HomeCrumb />);
  await act(async () => {});
  expect(screen.getByRole("link", { name: "Explore" })).toHaveAttribute("aria-current", "page");
  expect(screen.getByRole("link", { name: "Overview" })).toHaveAttribute("href", "/dashboard");
  act(() => setScope("org_acme"));
  expect(screen.queryByRole("link", { name: "Explore" })).toBeNull();
  expect(screen.getByText("Home")).toBeInTheDocument();
});
