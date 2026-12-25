import type { ReactNode } from "react";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { appsApi, type Run, type Service } from "@/lib/apps-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { useKept } from "../settings";
import { When } from "./alerts-when";
import type { Desk } from "./desk";
import { Goal } from "./figures-goal";
import type { Figures } from "./figures-read";
import { useSettings } from "./settings-save";
import { Work } from "./settings-work";

vi.mock("@/lib/roll-api", async (original) => ({ ...(await original<object>()), callQuiet: vi.fn(async () => []) }));
const sent = vi.spyOn(appsApi, "update");
beforeEach(() => void sent.mockReset().mockResolvedValue({} as Service));

let at = 0;
const desk = (run: Partial<Run>) => {
  const id = `svc_${++at}`;
  return {
    app: {
      id,
      name: "production",
      env: { value: { name: "production" } },
      service: { value: { id, name: "shop", run: { type: "web", ...run }, environments: [{ name: "production" }] } },
      again: async () => {},
      act: async (_what: string, _failed: string, run: () => Promise<unknown>) => (await run(), true),
    },
    project: { id: "prj_1", resources: [{ kind: "stream", ref: "st_1" }] } as unknown as WorkspaceProject,
    rights: { service: true, deploy: true },
    go: vi.fn(),
    asked: {},
  } as unknown as Desk;
};
function Set({ of, children }: { of: Desk; children: (s: ReturnType<typeof useSettings>) => ReactNode }) {
  return children(useSettings(of, useKept));
}
const type = (label: string, value: string) => fireEvent.change(screen.getByLabelText(label), { target: { value } });
const press = (name: string | RegExp) => fireEvent.click(screen.getByRole("button", { name }));

/** Each of these is written as a whole list, so what somebody doesn't change has to go with it. */
it("keeps the other routes that are watched, and every other alert, when one is added or taken away", async () => {
  const checkout = { route: "/checkout", method: "POST", error_pct: 2 };
  const users = { route: "/users", p95_ms: 1500 };
  const alerts = { memory_pct: 80, error_pct: 7, routes: [checkout, users], metrics: [{ name: "queue_depth", above: 100 }] };
  const of = desk({ alerts } as Partial<Run>);
  render(<When desk={of} />);
  press(/^More to watch for/);
  press("Add a route");
  type("/checkout", "/pay");
  type("Share that fails, in %", "5");
  press("Add");
  await waitFor(() => expect(sent).toHaveBeenCalledTimes(1));
  expect(sent.mock.calls[0][1].run?.alerts).toMatchObject({ ...alerts, routes: [checkout, users, { route: "/pay", error_pct: 5 }] });
  press("Stop watching /users");
  await waitFor(() => expect(sent).toHaveBeenCalledTimes(2));
  expect(sent.mock.calls[1][1].run?.alerts).toMatchObject({ ...alerts, routes: [checkout] });
});

it("keeps a stream's other topics when one goes elsewhere or stops, and what the form doesn't ask for", async () => {
  const orders = { stream: "st_1", topic: "orders", group: "web", path: "/events", dead_letter: "refused", max_attempts: 3 };
  const audit = { stream: "st_1", topic: "audit", group: "web", path: "/audit" };
  const of = desk({ push: [orders, audit] } as Partial<Run>);
  render(<Set of={of}>{(s) => <Work s={s} />}</Set>);
  press("Change where orders goes");
  type("/events", "/orders");
  press("Save");
  await waitFor(() => expect(sent).toHaveBeenCalledTimes(1));
  expect(sent.mock.calls[0][1]).toEqual({ run: { push: [{ ...orders, path: "/orders" }, audit] } });
  press("Stop sending orders");
  await waitFor(() => expect(sent).toHaveBeenCalledTimes(2));
  expect(sent.mock.calls[1][1]).toEqual({ run: { push: [audit] } });
});

it("keeps the goals of single routes when the app's own changes", async () => {
  const slo = { objective: 99.9, routes: [{ route: "/checkout", method: "POST", objective: 99.95, latency_ms: 800 }] };
  const of = desk({ slo } as Partial<Run>);
  render(<Goal desk={of} figures={{ run: { slo }, goal: { again: async () => {} } } as unknown as Figures} />);
  press("Change the goal");
  type("Share that should go well, in %", "99.5");
  press("Save");
  await waitFor(() => expect(sent).toHaveBeenCalledTimes(1));
  expect(sent.mock.calls[0][1]).toEqual({ run: { slo: { ...slo, objective: 99.5 } } });
});
