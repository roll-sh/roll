import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { beforeEach, expect, it, vi } from "vitest";
import { ConfirmHost } from "@/components/confirm-dialog";
import { notifyTokenChanged } from "@/lib/code-token";
import type { SearchCluster } from "@/lib/search-api";
import { createResource } from "@/lib/workspace-resources";
import type { Can } from "../page";
import { First } from "./connect";
import { SearchHere, useBranches } from "./data";
import { Settings } from "./settings-place";
import { OneWatch } from "./watch-one";
import { Rated } from "./words-rated";

const rights = { change: true, manage: true, contents: true };
const can: Can = { ...rights, anywhere: rights, ask: rights, in: () => can };
const closed = vi.fn();
vi.mock("../address", async (all) => ({ ...(await all<object>()), usePageAddress: () => ({ asked: {}, go: () => {}, link: () => "" }) }));
vi.mock("../open", async (all) => ({ ...(await all<object>()), useOpenCard: () => ({ card: { ref: "sc_1", name: "catalog" }, project: { id: "", resources: [] }, can, usedBy: [], actions: [], close: closed, remove: () => {} }) }));

const c = { id: "sc_1", name: "catalog", username: "elastic", flavor: "elasticsearch", url: "https://catalog.example", host: "catalog.example", port: 443, created_at: 1, stored_bytes: 1, parent_id: null, protected: false, ip_allowlist: [], browser_origins: [], history_window_s: 86_400, idle_timeout_s: 300, max_in_flight: 64, max_body_mb: 100, status: { state: "loaded", in_flight: 0 } } as unknown as SearchCluster;
const KEY = "a2V5OnNlY3JldA==";
let sent: [string, unknown][] = [];
beforeEach(() => {
  sent = [];
  closed.mockReset();
  localStorage.clear();
  Element.prototype.scrollTo = () => {};
  globalThis.fetch = vi.fn(async (url: string, init: RequestInit = {}) => {
    const { pathname } = new URL(url, "http://roll.test");
    const path = pathname.replace("/v1/search/clusters/sc_1", "");
    const body = init.body ? JSON.parse(String(init.body)) : undefined;
    const reads = !init.method || init.method === "GET";
    if (!reads && path !== "/request" && !path.endsWith("/search")) sent.push([`${init.method} ${path}`, body]);
    if (path === "/request" && body.method === "DELETE") sent.push([`DELETE ${body.path}`, undefined]);
    const answers = (): unknown => {
      if (path === "/browser-keys" && !reads) return { id: "bk_1", name: body.name, api_key: KEY, application: body.application, created_at: 1 };
      if (path === "/browser-keys") return { keys: [] };
      // As a server before the list: its keys are asked of the cluster itself.
      if (path === "/keys" && !reads) return { id: "k_1", name: body.name, api_key: KEY, url: c.url };
      if (path === "/request") return { status: 200, body: JSON.stringify(body.path === "/_security/api_key" ? { api_keys: [{ id: "k_0", name: "shop", creation: 1, invalidated: false }] } : {}) };
      if (path === "/password") return { ...c, password: KEY };
      if (path === "") return c;
      if (pathname === "/v1/search/clusters") return reads ? [c] : { ...c, password: KEY };
      return reads ? undefined : {};
    };
    const answer = answers();
    return new Response(JSON.stringify(answer ?? { error: "not found" }), { status: answer ? 200 : 404, headers: { "content-type": "application/json" } });
  }) as unknown as typeof fetch;
});

let here: ReturnType<typeof useBranches>;
function Page({ first, children }: { first?: boolean; children?: ReactNode }) {
  here = useBranches(c, async () => {}, can);
  return (
    <>
      <ConfirmHost />
      {here && <SearchHere.Provider value={here}>{children ?? (first ? <First /> : <Settings />)}</SearchHere.Provider>}
    </>
  );
}
const type = (label: string, value: string) => fireEvent.change(screen.getByLabelText(label), { target: { value } });
const press = (name: string | RegExp) => fireEvent.click(screen.getByRole("button", { name }));
/** What the question says, once it's there. */
const asked = async (says: RegExp) => within((await screen.findByText(says)).closest<HTMLElement>("[role=dialog], [role=alertdialog]")!);

it("makes a key under Connect only for what's named, and covers it until somebody looks", async () => {
  const { container } = render(<Page first />);
  expect(screen.getByText("It reads and writes every index.")).toBeInTheDocument();
  type("What it's for", "shop");
  type("Indexes it reaches", "products, logs-*");
  expect(sent).toEqual([]);
  press("Make a key");
  await screen.findByText(/roll can't show it again/);
  expect(sent).toEqual([["POST /keys", { name: "shop", access: "data", indices: ["products", "logs-*"] }]]);
  expect(container.innerHTML).not.toContain(KEY);
  press("Show");
  expect(container.innerHTML).toContain(KEY);
  fireEvent.blur(window);
  expect(container.innerHTML).not.toContain(KEY);
  expect(JSON.stringify({ ...localStorage })).not.toContain(KEY);
});

it("takes a key back only once somebody says so", async () => {
  render(<Page />);
  press("Show its keys");
  fireEvent.click(await screen.findByLabelText("Revoke shop"));
  const no = await asked(/refused from the next request on/);
  fireEvent.click(no.getByRole("button", { name: "Cancel" }));
  await waitFor(() => expect(screen.queryByText(/refused from the next request on/)).toBeNull());
  expect(sent).toEqual([]);
  fireEvent.click(screen.getByLabelText("Revoke shop"));
  fireEvent.click((await asked(/refused from the next request on/)).getByRole("button", { name: "Revoke" }));
  await waitFor(() => expect(sent).toEqual([["DELETE /keys/k_0", undefined]]));
});

it("makes a page's key for one application, and none with a filter that can't be read", async () => {
  const { container } = render(<Page />);
  fireEvent.click(await screen.findByText("Make a key for a page"));
  type("What it's for", "shop.example.com");
  type("Which application", "products-search");
  fireEvent.click(screen.getByText("Pace, a filter, keys for each customer"));
  const filter = container.querySelector<HTMLInputElement>("[name=filter]")!;
  fireEvent.change(filter, { target: { value: "public" } });
  press("Make the key");
  await screen.findByText(/The filter isn't JSON/);
  expect(sent).toEqual([]);
  fireEvent.change(filter, { target: { value: '{"term":{"public":true}}' } });
  press("Make the key");
  await screen.findByText("shop.example.com is made");
  expect(sent).toMatchObject([["POST /browser-keys", { name: "shop.example.com", application: "products-search", filter: { term: { public: true } } }]]);
  expect(container.innerHTML).not.toContain(KEY);
});

it("shuts everybody else out only once somebody says so", async () => {
  render(<Page />);
  fireEvent.click(screen.getByText("Add a network"));
  type("Address or network", "203.0.113.0/24");
  press("Add");
  fireEvent.click((await asked(/Everybody else is refused/)).getByRole("button", { name: "Cancel" }));
  await screen.findByText("It's still open from everywhere.");
  expect(sent).toEqual([]);
});

it("changes the password only once somebody says so, and covers the new one", async () => {
  const { container } = render(<Page />);
  press("New password");
  const sure = await asked(/Whatever uses the old one is refused/);
  expect(sent).toEqual([]);
  fireEvent.click(sure.getByRole("button", { name: "New password" }));
  await screen.findByText("It has a new password");
  expect(sent.map(([what]) => what)).toEqual(["POST /password"]);
  expect(container.innerHTML).not.toContain(KEY);
});

it("deletes the cluster only once its name is typed", async () => {
  render(<Page />);
  press("Delete cluster");
  type("Type catalog to confirm", "catalo");
  fireEvent.submit(screen.getByLabelText("Type catalog to confirm"));
  expect(sent).toEqual([]);
  type("Type catalog to confirm", "catalog");
  fireEvent.submit(screen.getByLabelText("Type catalog to confirm"));
  await waitFor(() => expect(closed).toHaveBeenCalled());
  expect(sent).toEqual([["DELETE ", undefined]]);
});

it("goes back in time only once its name is typed", async () => {
  render(<Page first />);
  void here!.back(c, Math.floor(Date.now() / 1000) - 900);
  const sure = await asked(/is undone, whoever did it/);
  expect(sure.getByRole("button", { name: "Take it back" })).toBeDisabled();
  fireEvent.change(sure.getByRole("textbox"), { target: { value: "catalog" } });
  fireEvent.click(sure.getByRole("button", { name: "Take it back" }));
  await waitFor(() => expect(sent.map(([what]) => what)).toEqual(["POST /reset"]));
});

it("puts back what it held only once its name is typed, from that copy", async () => {
  render(<Page first />);
  void here!.putBack({ ...c, id: "sc_copy", name: "catalog-undo-x1", parent_id: "sc_1", parent_at: 1000 } as SearchCluster);
  const sure = await asked(/no copy of that is kept/);
  expect(sure.getByRole("button", { name: "Put it back" })).toBeDisabled();
  fireEvent.submit(sure.getByRole("textbox"));
  expect(sent).toEqual([]);
  fireEvent.change(sure.getByRole("textbox"), { target: { value: "catalog" } });
  fireEvent.click(sure.getByRole("button", { name: "Put it back" }));
  await waitFor(() => expect(sent).toEqual([["POST /reset", { from: "sc_copy" }]]));
});

it("shows whoever made it its password, covered, until they have it, and nobody who signs in after them", async () => {
  const stored = () => JSON.stringify([{ ...localStorage }, { ...sessionStorage }, location.href, history.state]);
  expect(await createResource("search", "catalog", "prj_a", { backups: false })).toEqual({ ref: "sc_1", outside: undefined });
  expect(sent.splice(0)).toEqual([["POST /v1/search/clusters", { name: "catalog", backups: false }]]);
  const { container, unmount } = render(<Page first />);
  const box = within(screen.getByText("Its password").closest<HTMLElement>(".se-once")!);
  expect(container.innerHTML).not.toContain(KEY);
  fireEvent.click(box.getByRole("button", { name: "Show" }));
  expect(container.innerHTML).toContain(KEY);
  expect(stored()).not.toContain(KEY);
  unmount();
  // It's still there when they come back, until they say they have it.
  render(<Page />);
  fireEvent.click(await screen.findByRole("button", { name: "I have it" }));
  expect(screen.queryByText("Its password")).toBeNull();
  cleanup();

  await createResource("search", "catalog", "prj_a");
  expect(sent).toEqual([["POST /v1/search/clusters", { name: "catalog" }]]);
  // The answer to what the one before them made comes late.
  const late = createResource("search", "catalog", "prj_a");
  act(() => notifyTokenChanged());
  await act(async () => void (await late));
  render(<Page first />);
  expect(screen.queryByText("Its password")).toBeNull();
});

const LOST = [
  ["a list of ratings", <Rated list={{ name: "best", queries: 2, ratings: 6, updated_at_ms: 1 } as never} close={() => {}} changed={async () => {}} gone={() => {}} />, /that can't be undone/, "DELETE /judgments/best"],
  ["a watch", <OneWatch row={{ _id: "errors", status: { state: { active: true } }, watch: {} } as never} stopped={false} again={async () => {}} gone={() => {}} />, /nobody is told any more/, "DELETE /_watcher/watch/errors"],
] as const;
for (const [what, one, says, goes] of LOST)
  it(`deletes ${what} only once somebody says so`, async () => {
    render(<Page>{one}</Page>);
    press("Delete");
    const sure = await asked(says);
    expect(sent).toEqual([]);
    fireEvent.click(sure.getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(sent).toEqual([[goes, undefined]]));
  });
