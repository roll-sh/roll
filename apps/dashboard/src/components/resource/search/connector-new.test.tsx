import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ConfirmHost } from "@/components/confirm-dialog";
import { NewConnector } from "./connector-new";
import { SearchHere, type Search } from "./data";

let there: Response | undefined;
/** What the cluster answers when it's asked for a connector of that name. */
let named: number;
let sent: string[];
const made = vi.fn(async () => {});
beforeEach(() => {
  there = undefined;
  named = 404;
  sent = [];
  made.mockClear();
  vi.stubGlobal("fetch", async (url: string, init: RequestInit = {}) => {
    if (url.endsWith("/indices")) return there?.clone() ?? Response.json({ error: "it's busy" }, { status: 503 });
    const { method, path } = JSON.parse(String(init.body)) as { method: string; path: string };
    if (method !== "GET") sent.push(`${method} ${path}`);
    return Response.json({ status: method === "GET" ? named : 200, headers: [], json: true, took_ms: 1, truncated: false, body: "{}" });
  });
});
afterEach(() => void vi.unstubAllGlobals());
/** One for a Postgres database, with all that's needed typed. */
function filled() {
  const { container } = render(
    <SearchHere.Provider value={{ cluster: { id: "sc_1", idle_timeout_s: 300, status: { state: "loaded" } }, can: { change: true, manage: true, contents: true } } as unknown as Search}>
      <ConfirmHost />
      <NewConnector kind="database" choose={() => {}} own={() => {}} all={[]} made={made} />
    </SearchHere.Provider>,
  );
  for (const [name, value] of Object.entries({ host: "db.example.com", database: "app", username: "reader", password: "secret" })) fireEvent.input(container.querySelector(`[name=${name}]`)!, { target: { value } });
}
const start = () => fireEvent.click(screen.getByRole("button", { name: "Start filling it" }));

it("fills no index while it can't read which are there, and one with documents only once somebody says so", async () => {
  filled();
  start();
  await screen.findByText(/Couldn't read which indexes are there/);
  expect(sent).toEqual([]);

  there = Response.json([{ index: "content-app", uuid: "u", health: "green", status: "open", primaries: 1, replicas: 0, docs: 1200, deleted_docs: 0, size_bytes: 1, primary_size_bytes: 1 }]);
  start();
  const asked = async () => within((await screen.findByText(/^Fill content-app\?/)).closest<HTMLElement>("[role=dialog], [role=alertdialog]")!);
  const no = await asked();
  expect(no.getByText(/there already with 1,200 documents/)).toBeInTheDocument();
  fireEvent.click(no.getByRole("button", { name: "Cancel" }));
  await waitFor(() => expect(screen.getByRole("button", { name: "Start filling it" })).toBeEnabled());
  expect(sent).toEqual([]);

  start();
  fireEvent.click((await asked()).getByRole("button", { name: "Fill it anyway" }));
  await waitFor(() => expect(made).toHaveBeenCalled());
  expect(sent[0]).toBe("PUT /_connector/app");
});

it.each([200, 500])("puts no connector over one of its name, nor where the look for it answers %i", async (status) => {
  named = status;
  there = Response.json([]);
  filled();
  start();
  await screen.findByRole("alert");
  await waitFor(() => expect(screen.getByRole("button", { name: "Start filling it" })).toBeEnabled());
  expect(sent).toEqual([]);
  expect(made).not.toHaveBeenCalled();
});
