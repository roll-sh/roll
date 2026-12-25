import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { confirmAction } from "@/components/confirm-dialog";
import { forgetKnown } from "@/lib/known";
import { call, callQuiet } from "@/lib/roll-api";
import { OpenCard } from "../open";
import { OpenTasks } from "./data";
import { Settings } from "./settings";

vi.mock("@/lib/roll-api", async (whole) => ({ ...(await whole<object>()), call: vi.fn(), callQuiet: vi.fn() }));
vi.mock("@/components/confirm-dialog", async (whole) => ({ ...(await whole<object>()), confirmAction: vi.fn() }));
vi.mock("../who-can", async (whole) => ({ ...(await whole<object>()), WhoCan: () => null, AppsThatCan: () => null, KeysThatCan: () => null }));
vi.mock("../address", async (whole) => ({ ...(await whole<object>()), usePageAddress: () => ({ asked: {}, go: () => {}, link: () => "#" }) }));

/** A server that doesn't say when they changed gives a service only the current one. */
it("names every connected service that refuses roll's calls after the signing keys change, before anything changes", async () => {
  Element.prototype.scrollTo = () => {};
  vi.mocked(confirmAction).mockReset().mockResolvedValue(false);
  // billing is in another project, so only its key tells of it.
  const shown = [{ id: "svc_1", name: "shop" }];
  const read = async (path: string) => (path.endsWith("/stats") ? { nodes: [], queues: [] } : path.endsWith("/roles") ? { products: [] } : path.endsWith("/services/svc_2") ? { name: "billing", environments: [] } : path.endsWith("/api-keys") ? [{ id: "k1", name: "roll apps svc_2", prefix: "rlt", created_at: 0 }] : []);
  forgetKnown();
  vi.mocked(callQuiet).mockReset().mockImplementation(read as never);
  vi.mocked(call).mockReset().mockImplementation((async (method: string, path: string) => (method === "GET" ? read(path) : {})) as never);
  const again = async () => {};
  const tasks = { base: "/v1/tasks", fns: [], busy: null, functions: { value: [], again }, schedules: { value: [], again } };
  render(
    <OpenCard value={{ card: { ref: "default", name: "Tasks" }, can: { change: true, manage: true, contents: true }, usedBy: shown, close: () => {} } as never}>
      <OpenTasks value={tasks as never}>
        <Settings />
      </OpenTasks>
    </OpenCard>,
  );
  const button = await screen.findByRole("button", { name: "Change them" });
  await waitFor(() => expect(button).toBeEnabled());
  fireEvent.click(button);
  await waitFor(() => expect(confirmAction).toHaveBeenCalledTimes(1));
  const [said, how] = vi.mocked(confirmAction).mock.calls[0]!;
  expect(said).toMatch(/shop and billing refuse roll's calls from then on, until they're deployed again/);
  expect(how).toMatchObject({ danger: true });
  expect(vi.mocked(call).mock.calls.filter(([, path]) => path.endsWith("/rotate"))).toEqual([]);
});
