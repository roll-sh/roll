import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { ConfirmHost } from "@/components/confirm-dialog";
import type { NosqlDb } from "@/lib/nosql-api";
import { useBranches } from "./data";

const canvas = vi.hoisted(() => ({ place: vi.fn(), unplace: vi.fn() }));
vi.mock("../address", async (all) => ({ ...(await all<object>()), usePageAddress: () => ({ asked: {}, go: () => {}, link: () => "" }) }));
vi.mock("../open", async (all) => ({ ...(await all<object>()), useOpenCard: () => ({ project: { id: "prj_1", resources: [] } }) }));
vi.mock("@/lib/workspace-store", async (all) => ({ ...(await all<object>()), workspace: canvas, workspaceState: () => ({ projects: [{ id: "prj_1", resources: [] }] }) }));

const db = (id: string, name: string, parent_id: string | null) => ({ id, name, parent_id, masking: {}, settings: {}, state: "idle", created_at: 1 }) as unknown as NosqlDb;
const [root, dev, one, two, deep] = [db("n1", "shop", null), db("n2", "dev", "n1"), db("n3", "try-a", "n2"), db("n4", "try-b", "n2"), db("n5", "deep", "n3")];
let deleted: string[] = [];
// What was read is kept from one test to the next: the one that deletes comes last.
beforeEach(() => {
  deleted = [];
  canvas.place.mockReset().mockResolvedValue(undefined);
  canvas.unplace.mockReset().mockResolvedValue(undefined);
  globalThis.fetch = vi.fn(async (url: string, init: RequestInit = {}) => {
    const { pathname } = new URL(url, "http://roll.test");
    if (init.method === "DELETE") deleted.push(pathname.split("/").at(-1)!);
    return new Response(JSON.stringify(pathname.endsWith("/databases") ? [root, dev, one, two, deep].filter((d) => !deleted.includes(d.id)) : {}), { status: 200, headers: { "content-type": "application/json" } });
  }) as unknown as typeof fetch;
});

function Page() {
  const here = useBranches(root, async () => {});
  return (
    <>
      <ConfirmHost />
      {here && here.all.length > 4 && <button onClick={() => void here.remove(here.all.find((d) => d.name === "dev")!)}>Delete dev</button>}
      <p>{here?.doing.n2?.failed}</p>
    </>
  );
}
async function removeDev() {
  render(<Page />);
  fireEvent.click(await screen.findByText("Delete dev"));
  await screen.findByText(/try-a and try-b were made from it and stay, each with a card of its own/);
  fireEvent.click(screen.getByRole("button", { name: "Delete" }));
}

it("deletes nothing when one of them can't have a card", async () => {
  canvas.place.mockResolvedValueOnce(undefined).mockRejectedValueOnce(new Error("Only admins place it"));
  await removeDev();
  await screen.findByText("Nothing is deleted: try-b can't have a card of its own. Only admins place it.");
  expect(deleted).toEqual([]);
  expect(canvas.unplace.mock.calls.map((c) => c[2])).toEqual(["n3"]);
});

it("deletes a branch alone, and those made from it get cards first", async () => {
  canvas.place.mockImplementation(async () => void expect(deleted).toEqual([]));
  await removeDev();
  await waitFor(() => expect(deleted).toEqual(["n2"]));
  // What was made from those stays under them.
  expect(canvas.place.mock.calls.map((c) => c[2])).toEqual(["n3", "n4"]);
});
