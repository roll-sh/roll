import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { appsApi, type Transfer } from "@/lib/apps-api";
import { forgetKnown } from "@/lib/known";
import type { WorkspaceProject } from "@/lib/workspace-api";
import type { Address } from "../../resource/address";
import { useKept } from "../../resource/settings";
import { Offers, useOffers } from "./offers";
import { CopyText } from "./parts";

const offer = { id: "tr_1", service: "svc_9", service_name: "billing", from_project: "prj_theirs", to_project: "prj_1", by: "usr_9", created_at: 1, expires_at: 9e12, state: "pending" } as unknown as Transfer;
const waits = vi.hoisted(() => ({ now: [] as unknown[] }));
vi.mock("@/lib/roll-api", async (orig) => ({ ...(await orig<typeof import("@/lib/roll-api")>()), call: async (_: string, path: string) => (path.endsWith("/transfers") ? waits.now : []) }));
vi.mock("@/lib/workspace-store", async (orig) => ({ ...(await orig<typeof import("@/lib/workspace-store")>()), loadWorkspace: vi.fn(async () => {}) }));

const project = { id: "prj_1", name: "shop", role: "admin", resources: [] } as unknown as WorkspaceProject;
function Section() {
  const offers = useOffers(project, true);
  return <Offers project={project} may kept={useKept()} address={{} as Address} offers={offers} />;
}
beforeEach(() => {
  forgetKnown();
  waits.now = [offer];
});

it("takes an app somebody offers once it's said what that means, and tells what stayed behind", async () => {
  const accept = vi.spyOn(appsApi, "acceptTransfer").mockImplementation(async () => {
    waits.now = [];
    return { id: "svc_9", dropped: ["the link to proj_1"], left_out: [], domains: [], paused: ["production"], source: { kind: "image", image: "nginx" } } as unknown as Awaited<ReturnType<typeof appsApi.acceptTransfer>>;
  });
  render(<Section />);
  fireEvent.click(await screen.findByRole("button", { name: "Take it…" }));
  expect(accept).not.toHaveBeenCalled();
  expect(screen.getByText(/^It's stopped\. Nothing of it runs until you start it/)).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Take it" }));
  await waitFor(() => expect(accept).toHaveBeenCalledWith("tr_1"));
  expect(await screen.findByText("Stayed behind: the link to proj_1")).toBeTruthy();
});

it("copies the project's id, which whoever offers one needs", async () => {
  const copied = vi.fn(async () => {});
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: copied } });
  render(<CopyText text="prj_1" />);
  fireEvent.click(screen.getByRole("button", { name: "Copy prj_1" }));
  await waitFor(() => expect(copied).toHaveBeenCalledWith("prj_1"));
  Reflect.deleteProperty(navigator, "clipboard");
});
