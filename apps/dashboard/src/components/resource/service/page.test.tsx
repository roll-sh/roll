import type { AnyRouter } from "@tanstack/react-router";
import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { searchOf, Address, Here } from "../address";
import { OpenCard } from "../open";
import type { Can, PageCard } from "../page";
import page from "./page";

const live = vi.hoisted(() => ({ is: false }));
vi.mock("@/lib/roll-api", async (original) => ({
  ...(await original<object>()),
  callQuiet: vi.fn(async (path: string) => {
    if (/^\/v1\/apps\/services\/[^/]+$/.test(path)) return { id: path.split("/").pop(), name: "shop", source: { kind: "upload" }, run: { type: "web", cpu: 1, memory_mb: 512 }, links: [], environments: [{ name: "production", state: "running" }] };
    if (path.endsWith("/environments/production")) return { name: "production", state: "running", domains: [], instances: live.is ? [{ id: "i1", state: "running" }] : [], active: live.is ? { id: "dep_1" } : null };
    if (path === "/v1/apps/ssh") return { listening: true, host: "ssh.roll.test", port: 2222, fingerprint: "SHA256:x" };
    if (/\/(deploys|jobs|activity\?all=1)$/.test(path)) return [];
    throw new Error("not in this test");
  }),
}));
const can = { change: true, manage: true, contents: true, in: () => can, anywhere: { change: true, manage: true, contents: true }, ask: {} } as unknown as Can;
beforeEach(() => {
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  vi.stubGlobal("fetch", async () => new Response("{}", { status: 404 }));
  Element.prototype.scrollIntoView = () => {};
});

// Anybody can send such a link, and what a command holds ends in somebody's terminal.
it.each([
  ["overview", /^Copy roll up -s shop$/],
  ["shell", /^Copy roll apps ssh .* -e production$/],
  ["jobs", /^Copy roll apps run .* -e production -- node seed\.js$/],
])("puts an environment that only the address names in no command and on no button: %s", async (place, command) => {
  const first = place === "overview";
  live.is = !first;
  const ref = `svc_${place}`;
  const search = searchOf({ card: `service:${ref}`, env: "x;$(evil)`evil`|evil", place: first ? undefined : place });
  history.replaceState(null, "", "/dashboard/projects/prj_shop" + search);
  const router = { history: { location: window.location, subscribe: () => () => {} }, _scroll: {} } as unknown as AnyRouter;
  const card = { key: `service:${ref}`, kind: "service", ref, name: "shop", state: "online", stateLabel: "Online" } as unknown as PageCard;
  const project = { id: "prj_shop", name: "shop", resources: [] } as never;
  render(
    <Here value={{ address: new Address(router), search }}>
      <OpenCard value={{ card, project, can, usedBy: [], actions: [], close: () => {} }}>
        <page.Page card={card} project={project} can={can} />
      </OpenCard>
    </Here>,
  );
  await screen.findByText("This service has no x;$(evil)`evil`|evil environment.");
  if (place === "jobs") fireEvent.change(await screen.findByLabelText("Command to run"), { target: { value: "node seed.js" } });
  if (!first) fireEvent.click(await screen.findByText(place === "jobs" ? "More" : "From your terminal"));
  await screen.findByRole("button", { name: command });
  expect([...document.querySelectorAll("button, code, pre, input, textarea")].filter((e) => e.outerHTML.includes("evil"))).toEqual([]);
});
