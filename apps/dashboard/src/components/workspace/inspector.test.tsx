import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { RESOURCE_KINDS } from "@/lib/workspace-api";
import type { ResourceView } from "@/lib/workspace-resources";
import { ResourceSheet } from "./inspector";

vi.mock("@/components/link", () => ({ Link: ({ href, children }: { href: string; children: React.ReactNode }) => <a href={href}>{children}</a> }));
vi.mock("../on-demand", () => ({ onDemand: () => () => null }));
afterEach(() => (cleanup(), vi.unstubAllGlobals()));

const view = (kind: ResourceView["kind"], more: Partial<ResourceView> = {}): ResourceView => ({ kind, ref: kind, name: kind, sub: "", state: "online", stateLabel: "Running", meta: "", stats: [["stored", "2 GB"]], facts: [], connect: "it:1", href: `/dashboard/${kind}`, ...more });

it("a card's panel reads nothing: what's stored is never asked for or shown before somebody opens it", () => {
  const fetch = vi.fn(() => new Promise<Response>(() => {}));
  vi.stubGlobal("fetch", fetch);
  for (const kind of RESOURCE_KINDS) {
    render(<ResourceSheet view={view(kind)} spent={1.5} onClose={() => {}} />);
    expect(screen.getByRole("link", { name: /Open/ })).toHaveAttribute("href", `/dashboard/${kind}`);
    expect(screen.getByText("2 GB")).toBeInTheDocument();
    cleanup();
  }
  expect(fetch).not.toHaveBeenCalled();
});

it("only who may make a Tasks key is offered one", () => {
  const { rerender } = render(<ResourceSheet view={view("tasks", { href: undefined })} spent={null} onClose={() => {}} />);
  expect(screen.queryByRole("button", { name: "Make an API key" })).toBeNull();
  rerender(<ResourceSheet view={view("tasks", { href: undefined })} spent={null} admin onClose={() => {}} />);
  expect(screen.getByRole("button", { name: "Make an API key" })).toBeInTheDocument();
});

it("an app's panel tells what it uses from what uses it", () => {
  const open = vi.fn();
  render(<ResourceSheet view={view("service", { ref: "api", name: "api", uses: ["postgres:main"], builds: "acme/shop" })} spent={0} links={[view("postgres", { ref: "main", name: "main" }), view("service", { ref: "web", name: "web" }), view("repo", { ref: "acme/shop", name: "shop" })]} onOpen={open} onClose={() => {}} />);
  expect(screen.getByRole("region", { name: "Uses" })).toHaveTextContent("mainRunningshopRunning");
  expect(screen.getByRole("region", { name: "Used by" })).toHaveTextContent("webRunning");
  fireEvent.click(screen.getByRole("button", { name: /^web/ }));
  expect(open).toHaveBeenCalledWith(expect.objectContaining({ ref: "web" }));
});
