import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { appsApi, type AppEvent, type Service } from "@/lib/apps-api";
import { DeployChanges } from "./deploy-changes";
import type { May } from "./may";

vi.mock("@/lib/apps-api", async (orig) => {
  const real = await orig<typeof import("@/lib/apps-api")>();
  return { ...real, appsApi: { ...real.appsApi, activity: vi.fn(), environment: vi.fn(), pending: vi.fn(), redeploy: vi.fn() } };
});
vi.mock("@/lib/workspace-store", async (orig) => ({ ...(await orig<typeof import("@/lib/workspace-store")>()), refreshInventory: vi.fn(async () => {}) }));

const app = (id: string, name: string) => ({ id, name, source: { kind: "image", image: "acme/" + name }, run: { memory_mb: 256 }, environments: [] }) as unknown as Service;
const of = (service: string, name: string, env: string) => ({ service, name, env });
const row = (name: string) => within(screen.getByRole("checkbox", { name }).closest("li")!);
const box = (name: string) => screen.getByRole("checkbox", { name }) as HTMLInputElement;
/** `not`: what they may not deploy to. */
function open(changes: ReturnType<typeof of>[], { not = "", only, frozen = "" }: { not?: string; only?: string; frozen?: string } = {}) {
  vi.mocked(appsApi.environment).mockImplementation(async (id, name) => ({ name, active: { id: "dep_1", revision: null, created_at: 100 }, ...(name === frozen && { frozen: true, freeze: { reason: "Christmas" } }) }) as never);
  const look = { app: vi.fn(), stops: vi.fn(), role: vi.fn() };
  render(<DeployChanges changes={changes} services={[app("svc_web", "web"), app("svc_api", "api")]} may={{ deploys: (_key: string, env: string) => env !== not } as unknown as May} only={only} open onClose={() => {}} look={look} />);
  return look;
}
beforeEach(() => {
  vi.mocked(appsApi.redeploy).mockReset().mockResolvedValue({ id: "dep_2" } as never);
  vi.mocked(appsApi.pending).mockResolvedValue({ variables: { added: ["STRIPE_KEY"], removed: [], changed: [] }, run: ["memory_mb"], secrets: false });
  vi.mocked(appsApi.activity).mockResolvedValue([{ seq: 1, at: 200, kind: "audit.settings", service: "", environment: "", deployment: null, data: { changes: [{ key: "run.memory_mb", before: 512, after: 256 }] } } as AppEvent]);
});

describe("the changes that wait for a deploy", () => {
  it("says what each was and becomes, deploys what's picked, and says how each went", async () => {
    vi.mocked(appsApi.redeploy).mockImplementation(async (id) => {
      if (id === "svc_api") throw new Error("the project's plan is used up");
      return { id: "dep_2" } as never;
    });
    open([of("svc_web", "web", "production"), of("svc_web", "web", "staging"), of("svc_api", "api", "production")]);
    await waitFor(() => expect(screen.getAllByTitle("512 MB to 256 MB")).toHaveLength(3));
    expect(screen.getAllByText("STRIPE_KEY")).toHaveLength(3);
    fireEvent.click(box("web in Staging"));
    fireEvent.click(screen.getByRole("button", { name: "Deploy 2" }));
    await screen.findByText("The project's plan is used up.");
    expect(vi.mocked(appsApi.redeploy).mock.calls.map(([id, env]) => `${id}/${env}`).sort()).toEqual(["svc_api/production", "svc_web/production"]);
    // Only the one that failed is offered again.
    expect(screen.getByRole("button", { name: "Try 1 again" })).toBeTruthy();
  });

  it("says what's in the way before anything is pressed, and deploys around it", async () => {
    const look = open([of("svc_web", "web", "production"), of("svc_web", "web", "staging"), of("svc_api", "api", "preview")], { not: "production", frozen: "staging" });
    expect(await screen.findByText(/Deploys are stopped\. Christmas\./)).toBeTruthy();
    expect(row("web in Production").getByText(/You may not deploy to Production/)).toBeTruthy();
    expect([box("web in Production"), box("web in Staging"), box("api in Preview")].map((b) => [b.disabled, b.checked])).toEqual([[true, false], [true, false], [false, true]]);
    fireEvent.click(await screen.findByRole("button", { name: "Deploy 1" }));
    await waitFor(() => expect(vi.mocked(appsApi.redeploy).mock.calls).toEqual([["svc_api", "preview"]]));
    fireEvent.click(row("web in Production").getByRole("button", { name: "Ask" }));
    expect(look.role).toHaveBeenCalled();
  });

  it("asked for on one card, picks that one only", async () => {
    open([of("svc_web", "web", "production"), of("svc_api", "api", "production")], { only: "service:svc_api" });
    await waitFor(() => expect(box("api in Production").checked).toBe(true));
    expect(box("web in Production").checked).toBe(false);
  });
});
