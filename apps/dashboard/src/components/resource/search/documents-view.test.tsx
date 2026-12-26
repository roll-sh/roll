import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { SearchHere, type Search } from "./data";
import { Documents } from "./documents-view";
import type { Held } from "./indexes";
import { madeOf } from "./made";

type Doc = { id: string; seq: number; title: string; routing?: string };
let docs: Doc[];
let saved: { path: string; body: string }[];
/** Saving ends when this does. */
let slow: Promise<void> | undefined;
beforeEach(() => {
  docs = [{ id: "a", seq: 1, title: "Chair" }, { id: "b", seq: 2, title: "Table" }];
  saved = [];
  slow = undefined;
  vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener: () => {}, removeEventListener: () => {} }));
  vi.stubGlobal("fetch", async (url: string, init: RequestInit = {}) => {
    const { pathname, search } = new URL(url, "http://roll.test");
    if (pathname.endsWith("/shop/search")) return Response.json({ took: 1, hits: { total: { value: docs.length, relation: "eq" }, hits: docs.map((d) => ({ _index: "shop", _id: d.id, _routing: d.routing, _seq_no: d.seq, _primary_term: 1, _source: { title: d.title } })) } });
    if (init.method === "PUT") return saved.push({ path: pathname + search, body: String(init.body) }), await slow, Response.json({ result: "updated" });
    return Response.json({ error: "no route" }, { status: 404 });
  });
});
afterEach(() => vi.unstubAllGlobals());

const shop: Held = { name: "shop", stream: false, system: false, parts: [], docs: 2, bytes: 1, health: "green", closed: false };
const made = madeOf(JSON.stringify({ shop: { settings: { index: {} }, aliases: {}, mappings: { properties: { title: { type: "keyword" } } } } }));
const here = { cluster: { id: "sc_1", status: { state: "loaded" } }, can: { change: true, manage: true, contents: false }, again: async () => {}, write: () => {} } as unknown as Search;

it("keeps what's typed in a document while others are opened, and leads back to it until it's saved or left", async () => {
  const page = <SearchHere.Provider value={{ ...here, cluster: { ...here.cluster, id: "sc_kept" } }}><Documents of={shop} made={made} /></SearchHere.Provider>;
  const drawn = render(page);
  const rows = () => screen.findAllByTitle("Open row (Enter)");
  const field = () => screen.getByRole("textbox", { name: "The document as JSON" });
  const asks = () => !window.dispatchEvent(new Event("beforeunload", { cancelable: true }));
  fireEvent.click((await rows())[0]);
  fireEvent.click(await screen.findByRole("button", { name: "Change it" }));
  fireEvent.change(field(), { target: { value: '{"title":"Armchair"}' } });
  fireEvent.click(screen.getByRole("button", { name: "Add" }));
  fireEvent.change(field(), { target: { value: '{"title":"Lamp"}' } });
  fireEvent.click((await rows())[1]);
  expect(await screen.findByRole("button", { name: "Change it" })).toBeInTheDocument();
  expect((await rows()).map((r) => /not saved/.test(r.textContent!))).toEqual([true, false]);
  // Its row isn't among them any more, and somebody was on another page.
  docs = [docs[1]];
  drawn.rerender(<p />);
  expect(asks()).toBe(true);
  drawn.rerender(page);
  await waitFor(async () => expect(await rows()).toHaveLength(1));
  fireEvent.click(screen.getByRole("button", { name: "2 not saved" }));
  expect(field()).toHaveValue('{"title":"Armchair"}');
  let done = () => {};
  slow = new Promise((end) => (done = end));
  fireEvent.keyDown(field(), { key: "Enter", metaKey: true });
  await waitFor(() => expect(saved).toHaveLength(1));
  expect(saved[0]).toMatchObject({ path: expect.stringMatching(/\/a\?.*if_seq_no=1&/), body: '{"title":"Armchair"}' });
  // They leave, come back and type on in the other one before that save ends.
  drawn.rerender(<p />);
  drawn.rerender(page);
  await rows();
  fireEvent.click(screen.getByRole("button", { name: "Add" }));
  expect(field()).toHaveValue('{"title":"Lamp"}');
  fireEvent.change(field(), { target: { value: '{"title":"Lampshade"}' } });
  await act(async () => done());
  await waitFor(() => expect(screen.queryByText(/not saved/)).toBeNull());
  expect(asks()).toBe(true);
  drawn.rerender(<p />);
  drawn.rerender(page);
  fireEvent.click(await screen.findByRole("button", { name: "1 not saved" }));
  expect(field()).toHaveValue('{"title":"Lampshade"}');
  fireEvent.change(field(), { target: { value: "{\n  \n}" } });
  expect(screen.queryByText(/not saved/)).toBeNull();
  expect(asks()).toBe(false);
});

it("keeps the document somebody changes, with what they typed, when the documents are read again", async () => {
  render(<SearchHere.Provider value={here}><Documents of={shop} made={made} /></SearchHere.Provider>);
  fireEvent.click((await screen.findAllByTitle("Open row (Enter)"))[0]);
  fireEvent.click(await screen.findByRole("button", { name: "Change it" }));
  const field = () => screen.getByRole("textbox", { name: "The document as JSON" });
  fireEvent.change(field(), { target: { value: '{"title":"Armchair"}' } });
  const again = () => act(async () => void fireEvent.click(screen.getByRole("button", { name: "Read again" })));
  // Another one stands in its place, and somebody else changed it.
  docs = [{ id: "0", seq: 4, title: "Lamp" }, { id: "a", seq: 5, title: "Stool" }];
  await again();
  await waitFor(() => expect(screen.getByText("Lamp")).toBeInTheDocument());
  expect(field()).toHaveValue('{"title":"Armchair"}');
  // Not among them any more.
  docs = [docs[0]];
  await again();
  await waitFor(() => expect(screen.queryByText("Stool")).toBeNull());
  expect(field()).toHaveValue('{"title":"Armchair"}');
  // It's a change of the one they began with, so what the other one did isn't written over.
  fireEvent.keyDown(field(), { key: "Enter", metaKey: true });
  await waitFor(() => expect(saved).toHaveLength(1));
  expect(saved[0].path).toContain("if_seq_no=1&if_primary_term=1");
});

it("tells two documents with one id apart by their routing: what's typed in one isn't in the other", async () => {
  docs = [{ id: "a", routing: "north", seq: 1, title: "Chair" }, { id: "a", routing: "south", seq: 1, title: "Table" }];
  render(<SearchHere.Provider value={here}><Documents of={shop} made={made} /></SearchHere.Provider>);
  const change = async (row: number) => {
    fireEvent.click((await screen.findAllByTitle("Open row (Enter)"))[row]);
    fireEvent.click(await screen.findByRole("button", { name: "Change it" }));
    return screen.getByRole<HTMLTextAreaElement>("textbox", { name: "The document as JSON" });
  };
  fireEvent.change(await change(0), { target: { value: '{"title":"Armchair"}' } });
  const other = await change(1);
  expect(JSON.parse(other.value)).toEqual({ title: "Table" });
  fireEvent.change(other, { target: { value: '{"title":"Desk"}' } });
  fireEvent.keyDown(other, { key: "Enter", metaKey: true });
  await waitFor(() => expect(saved).toHaveLength(1));
  expect(saved[0]).toMatchObject({ path: expect.stringContaining("routing=south"), body: '{"title":"Desk"}' });
});
