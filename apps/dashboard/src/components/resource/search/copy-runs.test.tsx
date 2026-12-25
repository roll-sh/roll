import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ConfirmHost } from "@/components/confirm-dialog";
import type { MigrateStarted, SaasPlan } from "@/lib/search-migrate";
import { Runs } from "./copy-runs";
import { beginRun, findRun, forgetRun, useRun } from "./copying";
import { SearchHere, type Search } from "./data";

const ID = "sc_1";
const plan: SaasPlan = { id_field: "id", docs: 100, mappings: 3, default_fields: [], synonyms: 0, rules: 0, search_template: "shop", not_mapped: [], not_mapped_more: 0, notes: [] };
const ENDED = { completed: true, response: { total: 100, created: 12, canceled: "by user request" } };
const DONE = { completed: true, response: { total: 100, created: 100 } };
const FAILED = { completed: true, error: { type: "illegal_state_exception", reason: "the key was refused" } };

/** The cluster: its index, how the task it knows stands, and what it was told to delete. */
let index: { uuid: string; state?: string; aliases: object; docs: number } | undefined;
let task: { id: string; from: string; body?: object; /** It was told to stop, and hasn't yet. */ stopping?: boolean; /** The cluster doesn't know it any more. */ lost?: boolean; /** Its number is another copy's now. */ another?: boolean };
let later: MigrateStarted;
let deleted: string[];
beforeEach(() => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  index = { uuid: "u1", state: "copying", aliases: {}, docs: 14 };
  task = { id: "n:1", from: "meilisearch https://ms.example" };
  deleted = [];
  const says = (method: string, path: string): [number, unknown] => {
    if (path.startsWith("/_tasks?")) return [200, { nodes: task.body || task.lost ? {} : { n: { tasks: { [task.id]: { cancelled: task.stopping, description: `reindex from [${task.from}][shop] to [shop]`, status: { total: 100, created: 5 } } } } } }];
    if (path.startsWith("/_tasks/")) return task.lost ? [404, {}] : [200, { ...task.body, task: { description: `reindex from [${task.from}][shop] to [${task.another ? "logs" : "shop"}]` } }];
    if (method === "DELETE") return (deleted.push(path), [200, { acknowledged: true }]);
    if (!index) return [404, {}];
    if (path === "/shop/_count") return [200, { count: index.docs }];
    if (path === "/shop/refresh") return [200, {}];
    return [200, { shop: { settings: { index: { uuid: index.uuid } }, aliases: index.aliases, mappings: { _meta: { roll_import: { copy: { state: index.state, started_ms: 1 } } } } } }];
  };
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    if (url.endsWith("/migrate")) return Response.json({ indices: [later] });
    // An index's own requests have a route each.
    const [, own] = /\/indices(\/shop.*)$/.exec(url) ?? [];
    if (own) return Response.json(says(init.method!, own)[1]);
    const { method, path } = JSON.parse(String(init.body)) as { method: string; path: string };
    const [status, body] = says(method, path);
    return Response.json({ status, headers: [], json: true, took_ms: 1, truncated: false, body: JSON.stringify(body) });
  });
});
afterEach(() => {
  forgetRun(ID);
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

function Page() {
  const run = useRun(ID);
  return (
    <SearchHere.Provider value={{ cluster: { id: ID } } as unknown as Search}>
      <ConfirmHost />
      {run && <Runs run={run} taken={[]} open={() => {}} more={() => {}} />}
    </SearchHere.Provider>
  );
}
const MADE: MigrateStarted = { index: "shop", dest: "shop", task: "n:1", created: true, plan };
const begin = (row: MigrateStarted) => beginRun(ID, { form: { kind: "meilisearch", host: "ms.example", auth: "api_key", apiKey: "", username: "", password: "" }, from: "ms.example", rows: [row] }, { source: {} });
/** Lets it look twice, so that a copy that ended is seen to have. */
const looks = () => act(() => vi.advanceTimersByTimeAsync(10_000));
const offer = () => screen.queryByRole("button", { name: "Delete the index" });
const ask = async () => {
  fireEvent.click(offer()!);
  return within((await screen.findByText(/^Delete shop\?/)).closest<HTMLElement>("[role=dialog], [role=alertdialog]")!);
};

it("deletes the index a copy made and didn't finish, all of it, once somebody says so", async () => {
  begin(MADE);
  render(<Page />);
  await looks();
  expect(offer()).toBeNull();
  task.body = ENDED;
  await looks();
  const no = await ask();
  // What's in it, not what came.
  expect(no.getByText(/The whole index goes, with the 14 documents in it/)).toBeInTheDocument();
  fireEvent.click(no.getByRole("button", { name: "Cancel" }));
  await waitFor(() => expect(offer()).toBeEnabled());
  expect(deleted).toEqual([]);
  fireEvent.click((await ask()).getByRole("button", { name: "Delete" }));
  await screen.findByText("Deleted");
  expect(deleted).toEqual(["/shop"]);
});

it("never offers to delete an index whose first copy finished, when bringing what changed fails or is stopped", async () => {
  begin(MADE);
  render(<Page />);
  for (const [n, end] of [FAILED, ENDED].entries()) {
    await looks();
    index!.state = "done";
    task.body = DONE;
    await looks();
    later = { index: "shop", dest: "shop", step: "catch_up", task: `n:${n + 2}` };
    task = { id: later.task!, from: "meilisearch https://ms.example (catch up)" };
    fireEvent.click(screen.getByRole("button", { name: "Bring what changed" }));
    await looks();
    expect(screen.getByText("Copying")).toBeInTheDocument();
    task.body = end;
    await looks();
    expect(screen.getByText(end === FAILED ? "Failed" : "Stopped")).toBeInTheDocument();
    expect(offer()).toBeNull();
  }
});

it.each<[string, () => Promise<unknown> | void]>([
  ["was only found running", () => findRun(ID)],
  ["was found bringing what changed", () => ((task.from += " (catch up)"), findRun(ID))],
  ["goes into an index that was there", () => begin({ ...MADE, created: undefined, restarted: true })],
  ["was somebody else's already", () => begin({ ...MADE, note: "already copying into it" })],
  ["made an index that can't be read", () => ((index = undefined), begin(MADE))],
])("never offers to delete the index of a copy that %s", async (_, start) => {
  await start();
  render(<Page />);
  await looks();
  task.body = ENDED;
  await looks();
  expect(screen.getByText("Stopped")).toBeInTheDocument();
  expect(offer()).toBeNull();
});

it.each<[string, () => void]>([
  ["finished it", () => (index!.state = "done")],
  ["let another name lead to it", () => (index!.aliases = { products: {} })],
  ["made another one of its name", () => (index!.uuid = "u2")],
])("keeps the index when somebody else %s meanwhile", async (_, meanwhile) => {
  begin(MADE);
  render(<Page />);
  await looks();
  task.body = ENDED;
  await looks();
  meanwhile();
  fireEvent.click(offer()!);
  await screen.findByText(/isn't as this copy left it/);
  expect(screen.queryByText(/^Delete shop\?/)).toBeNull();
  expect(deleted).toEqual([]);
});

it.each<[string, () => void, RegExp, string]>([
  ["finished after all", () => (task.body = DONE), /finished after all/, "Here"],
  ["the cluster knows no more", () => (task.lost = true), /can't tell whether that copy finished/, "Stopped"],
  ["whose number another copy has now", () => ((task.body = DONE), (task.another = true)), /can't tell whether that copy finished/, "Stopped"],
])("keeps the index of a copy that was told to stop and %s", async (_, then, says, now) => {
  // As one from Elasticsearch: it doesn't say itself whether it's whole.
  index!.state = undefined;
  begin(MADE);
  render(<Page />);
  await looks();
  task.stopping = true;
  await looks();
  then();
  fireEvent.click(offer()!);
  await screen.findByText(says);
  expect(screen.getByText(now)).toBeInTheDocument();
  expect(screen.queryByText(/^Delete shop\?/)).toBeNull();
  expect(deleted).toEqual([]);
});

it.each<[string, () => void]>([
  ["knows it no more", () => (task.lost = true)],
  ["gave its number to another one", () => ((task.body = DONE), (task.another = true))],
])("deletes the index of a copy that wrote on it that it stopped, when the cluster slept since and %s", async (_, slept) => {
  begin(MADE);
  render(<Page />);
  await looks();
  task.body = ENDED;
  index!.state = "stopped";
  await looks();
  slept();
  const yes = await ask();
  fireEvent.click(yes.getByRole("button", { name: "Delete" }));
  await waitFor(() => expect(deleted).toEqual(["/shop"]));
});

it("keeps the index when its documents change while the question stands there", async () => {
  begin(MADE);
  render(<Page />);
  await looks();
  task.body = ENDED;
  await looks();
  const yes = await ask();
  index!.docs = 15;
  fireEvent.click(yes.getByRole("button", { name: "Delete" }));
  await screen.findByText(/Its documents changed meanwhile/);
  expect(deleted).toEqual([]);
});

it("says that others are being copied when a step finds no room, and doesn't wait for a turn that never comes", async () => {
  begin(MADE);
  render(<Page />);
  await looks();
  index!.state = "done";
  task.body = DONE;
  await looks();
  later = { index: "shop", dest: "shop", queued: true };
  fireEvent.click(screen.getByRole("button", { name: "Bring what changed" }));
  await screen.findByText("Others are being copied. Try again when one is done.");
  expect(screen.queryByText("Waits for its turn")).toBeNull();
  // It's offered again, and nothing sends it as a whole copy meanwhile.
  expect(screen.getByRole("button", { name: "Bring what changed" })).toBeEnabled();
  await looks();
  expect(screen.getByText("Here")).toBeInTheDocument();
});
