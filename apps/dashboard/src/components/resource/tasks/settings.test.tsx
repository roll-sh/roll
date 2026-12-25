import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { confirmAction } from "@/components/confirm-dialog";
import { forgetKnown } from "@/lib/known";
import { ApiError, call, callQuiet } from "@/lib/roll-api";
import { OpenCard } from "../open";
import { OpenTasks } from "./data";
import { Settings } from "./settings";

vi.mock("@/lib/roll-api", async (whole) => ({ ...(await whole<object>()), call: vi.fn(), callQuiet: vi.fn() }));
vi.mock("@/components/confirm-dialog", async (whole) => ({ ...(await whole<object>()), confirmAction: vi.fn() }));
vi.mock("../who-can", async (whole) => ({ ...(await whole<object>()), WhoCan: () => null, AppsThatCan: () => null, KeysThatCan: () => null }));
vi.mock("../address", async (whole) => ({ ...(await whole<object>()), usePageAddress: () => ({ asked: {}, go: () => {}, link: () => "#" }) }));

const connected = () => [{ id: "k1", name: "roll apps svc_2", prefix: "rlt", created_at: 0 }];
/** billing is in another project, so only its key tells of it. `signing`: what the server says of its keys, `billing`: what asking for that service answers. */
function open(signing: object | undefined, billing: () => object, keys: () => object[] = connected) {
  Element.prototype.scrollTo = () => {};
  vi.mocked(confirmAction).mockReset().mockResolvedValue(false);
  const read = async (path: string) =>
    path.endsWith("/stats") ? { nodes: [], queues: [], signing }
    : path.endsWith("/roles") ? { products: [] }
    : path.endsWith("/services/svc_1") ? { name: "shop", environments: [deployed(3000)] }
    : path.endsWith("/services/svc_2") ? billing()
    : path.endsWith("/api-keys") ? keys()
    : [];
  forgetKnown();
  vi.mocked(callQuiet).mockReset().mockImplementation(read as never);
  vi.mocked(call).mockReset().mockImplementation((async (method: string, path: string) => (method === "GET" ? read(path) : {})) as never);
  const again = async () => {};
  const tasks = { base: "/v1/tasks", fns: [], busy: null, functions: { value: [], again }, schedules: { value: [], again } };
  return render(
    <OpenCard value={{ card: { ref: "default", name: "Tasks" }, can: { change: true, manage: true, contents: true }, usedBy: [{ id: "svc_1", name: "shop" }], close: () => {} } as never}>
      <OpenTasks value={tasks as never}>
        <Settings />
      </OpenTasks>
    </OpenCard>,
  );
}
const deployed = (at: number) => ({ name: "production", ephemeral: false, active: { id: "dep_1", revision: null, created_at: at }, latest: null });

/** A server that doesn't say when they changed gives a service only the current one. */
it("names every connected service that refuses roll's calls after the signing keys change, before anything changes", async () => {
  open(undefined, () => ({ name: "billing", environments: [] }));
  const button = await screen.findByRole("button", { name: "Change them" });
  await waitFor(() => expect(button).toBeEnabled());
  fireEvent.click(button);
  await waitFor(() => expect(confirmAction).toHaveBeenCalledTimes(1));
  const [said, how] = vi.mocked(confirmAction).mock.calls[0]!;
  expect(said).toMatch(/shop and billing refuse roll's calls from then on, until they're deployed again/);
  expect(how).toMatchObject({ danger: true });
  expect(vi.mocked(call).mock.calls.filter(([, path]) => path.endsWith("/rotate"))).toEqual([]);
});

it("doesn't say that a service has the new signing keys when nobody could look, and says so before they change again", async () => {
  const signing = { made_at: 2000, changed_at: 2000, again: true };
  const first = open(signing, () => {
    throw new ApiError("no such service", 404);
  });
  const step = (await screen.findByText(/^shop has the new keys/)).closest("li")!;
  expect(step).not.toHaveAttribute("data-done");
  expect(step).toHaveTextContent("You can't open svc_2, so roll can't say whether it has the new keys. If it's still there, somebody in its project can tell you.");
  fireEvent.click(screen.getByRole("button", { name: "Change them again" }));
  await waitFor(() => expect(confirmAction).toHaveBeenCalledTimes(1));
  const [said, how] = vi.mocked(confirmAction).mock.calls[0]!;
  expect(said).toMatch(/^Change the signing keys again\?.*You can't open svc_2/);
  expect(how).toMatchObject({ danger: true });
  first.unmount();

  open(signing, () => ({ name: "billing", environments: [deployed(3000)] }));
  expect((await screen.findByText(/^shop and billing have the new keys/)).closest("li")).toHaveAttribute("data-done");
});

it("doesn't say that the services have the new signing keys when the list of them can't be read", async () => {
  open({ made_at: 2000, changed_at: 2000, again: true }, () => ({ name: "billing", environments: [deployed(3000)] }), () => {
    throw new ApiError("not now", 503);
  });
  const step = (await screen.findByText(/^shop has the new keys/)).closest("li")!;
  expect(step).not.toHaveAttribute("data-done");
  expect(step).toHaveTextContent("roll couldn't check whether every service that's connected has the new keys.");
  fireEvent.click(screen.getByRole("button", { name: "Change them again" }));
  await waitFor(() => expect(confirmAction).toHaveBeenCalledTimes(1));
  expect(vi.mocked(confirmAction).mock.calls[0]![0]).toMatch(/roll couldn't check whether every service/);
});
