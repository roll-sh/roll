import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { storageApi, type Bucket, type NotificationConfig } from "@/lib/storage-api";
import type { Known } from "../data";

const to = (id: string, destination: string): NotificationConfig => ({ id, type: "queue", destination, events: ["s3:ObjectCreated:*"], prefix: null, suffix: null });
const log = to("log", "arn:roll:streams:events:uploads"), jobs = to("jobs", "arn:roll:queues:shop:jobs"), iris = to("iris", "arn:roll:webhook:https://api.acme.com/files");
const having = (configurations: NotificationConfig[]) =>
  ({ name: "assets", replication: null, notifications: { configurations, event_bridge: false, webhook_secret: null, backlog: {} } }) as unknown as Bucket;
const bucket = having([log, jobs]) as Known;
vi.mock("../data", async (orig) => ({ ...(await orig<typeof import("../data")>()), useHere: () => ({ main: bucket, bucket, again: async () => {} }) }));
vi.mock("../../open", async (orig) => ({ ...(await orig<typeof import("../../open")>()), useOpenCard: () => ({ can: { manage: true, contents: true }, project: { id: "prj_shop", resources: [{ kind: "queue", ref: "vh_7k2" }] } }) }));

vi.mock("@/lib/workspace-store", () => ({ useWorkspace: () => ({ inventory: new Map([["queue:vh_7k2", { name: "shop" }]]) }) }));

const confirmAction = vi.hoisted(() => vi.fn<(message: string) => Promise<boolean>>());
vi.mock("@/components/confirm-dialog", () => ({ confirmAction }));
const { Sends } = await import("./sends");
const { useKept } = await import("../../settings");
function Page() {
  const kept = useKept();
  return (
    <>
      <Sends kept={kept} />
      <output>{kept.kept?.say}</output>
      {kept.kept?.undo && <button onClick={kept.kept.undo}>Undo</button>}
    </>
  );
}
const ids = (n: number) => saved.mock.calls[n][1].notifications!.configurations!.map((c) => c.id);
const saved = vi.spyOn(storageApi, "updateBucket");

it("changes only its own entry of a list somebody else added to meanwhile, and takes back only that", async () => {
  const read = vi.spyOn(storageApi, "bucket").mockResolvedValueOnce(having([log, jobs, iris]));
  saved.mockResolvedValueOnce(having([log, iris])).mockResolvedValueOnce(bucket);
  render(<Page />);
  confirmAction.mockResolvedValueOnce(false).mockResolvedValue(true);
  const stop = screen.getByRole("button", { name: /^Stop telling .*jobs/ });
  fireEvent.click(stop);
  await waitFor(() => expect(confirmAction).toHaveBeenCalledWith("Stop telling shop/jobs? It won't hear of this any more: New files.", { danger: true }));
  expect(saved).not.toHaveBeenCalled();
  fireEvent.click(stop);
  await waitFor(() => expect(saved).toHaveBeenCalledTimes(1));
  expect(ids(0)).toEqual(["log", "iris"]);

  read.mockResolvedValueOnce(having([log, iris]));
  fireEvent.click(await screen.findByRole("button", { name: "Undo" }));
  await waitFor(() => expect(saved).toHaveBeenCalledTimes(2));
  expect(ids(1)).toEqual(["log", "jobs", "iris"]);
});

it("calls queues by their name, and sends the id", async () => {
  const was = bucket.notifications.configurations;
  bucket.notifications.configurations = [to("a", "arn:roll:queues:vh_7k2:uploads"), to("b", "arn:roll:queues:vh_9x1:mail")];
  render(<Page />);
  expect(screen.getByText("shop/uploads")).toBeInTheDocument();
  expect(screen.getByText("mail")).toBeInTheDocument();
  expect(screen.queryByText(/vh_/)).toBeNull();
  vi.spyOn(storageApi, "bucket").mockResolvedValue(bucket);
  saved.mockReset().mockResolvedValue(bucket);
  fireEvent.click(screen.getByRole("button", { name: "Tell a queue or an app" }));
  expect(screen.getByRole("button", { name: "The queues it's in" })).toHaveTextContent("shop");
  fireEvent.change(screen.getByRole("textbox", { name: "Queue" }), { target: { value: "thumbs" } });
  fireEvent.click(screen.getByRole("button", { name: "Add" }));
  await waitFor(() => expect(saved).toHaveBeenCalled());
  expect(saved.mock.calls[0][1].notifications!.configurations!.at(-1)!.destination).toBe("arn:roll:queues:vh_7k2:thumbs");
  bucket.notifications.configurations = was;
});
