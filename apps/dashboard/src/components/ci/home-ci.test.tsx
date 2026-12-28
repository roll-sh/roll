import { render, screen } from "@testing-library/react";
import type { ReactNode } from "react";
import { beforeEach, expect, it, vi } from "vitest";
import { forgetKnown } from "@/lib/known";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { HomeCi } from "./home-ci";

vi.mock("@/components/link", () => ({ Link: ({ href, children, title }: { href: string; children: ReactNode; title?: string }) => <a href={href} title={title}>{children}</a> }));

const repo = (repo: string, minutes: number, running = 0) => ({ repo, owner: "acme", running, minutes, price_nanos: minutes * 1_200_000, last_at: 1_798_000_000_000, days: [{ day: new Date().toISOString().slice(0, 10), minutes }] });
let ran: object;
beforeEach(() => {
  forgetKnown();
  vi.stubGlobal("fetch", async (url: string) => Response.json(url.includes("/ci/usage") ? { plan: { free_minutes: 3000, vcpus: null, used_minutes: 1240, stops: false } } : ran));
});
const projects = [{ id: "prj_1", name: "Shop", resources: [{ kind: "ci", ref: "acme-inc/web", x: 0, y: 0, added_at: 0 }] }] as unknown as WorkspaceProject[];
const show = () => render(<HomeCi owners={["acme"]} projects={projects} scope="org_1" />);

it("shows the month against the free minutes, and each repository's part, which opens its card", async () => {
  ran = { available: true, accounts: [{ account: "acme-inc", owner: "acme", on: true }], repos: [repo("acme-inc/api", 340), repo("acme-inc/web", 900, 2), { ...repo("other/x", 5), owner: "somebody" }] };
  show();
  expect(await screen.findByText("1,240")).toBeInTheDocument();
  expect(await screen.findByText(/3,000 are free/)).toBeInTheDocument();
  expect(screen.getByText("2 running now")).toBeInTheDocument();
  expect(screen.getByRole("link", { name: /^web/ })).toHaveAttribute("href", "/dashboard/projects/prj_1?card=ci%3Aacme-inc%2Fweb");
  expect(screen.getByRole("link", { name: /^api/ })).toHaveAttribute("href", "/dashboard/open/ci/acme-inc/api");
  expect(screen.queryByText("x")).toBeNull();
});

it("is one line with the way to set it up before anything ran, and not there where roll has no machines", async () => {
  ran = { available: true, accounts: [], repos: [] };
  const { unmount } = show();
  expect(await screen.findByRole("link", { name: /Set up CI/ })).toHaveAttribute("href", "/dashboard?ci");
  unmount();
  forgetKnown();
  ran = { available: false, accounts: [], repos: [] };
  const { container } = show();
  await new Promise((r) => setTimeout(r, 30));
  expect(container).toBeEmptyDOMElement();
});
