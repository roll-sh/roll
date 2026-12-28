import { afterEach, expect, it, vi } from "vitest";
import { loadPage, type CardKind } from "@/components/resource/page";
import { cardAsks, cardIn } from "./first-asks";
import { askNow } from "./known";
import { apiUrl } from "./roll-api";

afterEach(() => vi.unstubAllGlobals());

const cards: [CardKind, string][] = [
  ["bucket", "photos"],
  ["ci", "acme-inc/web"],
  ["mcp_upstream", "mup_1"],
  ["mysql", "my-k3v9x2m7p4qa"],
  ["nosql", "ndb_1"],
  ["queue", "shop"],
  ["queue", "vh_0123456789abcdef0123"],
  ["redis", "rdb_1"],
  ["repo", "acme/shop"],
  ["search", "sc_1"],
  ["secrets", "prj_1"],
  ["service", "svc_1"],
  ["sqlite", "sq-k3v9x2m7p4qa"],
  ["stream", "st_1"],
  ["tasks", "default"],
  ["tasks", "orders"],
];

/** Else the page asks for something it had already, or its HTML for something nobody reads. */
it.each(cards)("what's asked for beside a %s's code (%s) is what its page asks for first", async (kind, ref) => {
  const fetched = vi.fn((_url: string) => new Promise<Response>(() => {}));
  const { before } = await loadPage(kind);
  vi.stubGlobal("fetch", fetched);
  askNow(() => before!(ref));
  await new Promise((go) => setTimeout(go, 20));
  expect(fetched.mock.calls.map(([url]) => url).sort()).toEqual(cardAsks(kind, ref).map(apiUrl).sort());
  // Loading a page's code takes a slow machine a while.
}, 60_000);

it("reads the card an address names, whatever it says", () => {
  expect(cardIn("?card=repo:acme/shop&place=pulls", "prj_1")).toEqual(["repo", "acme/shop"]);
  // A project's page shows no other project's secrets.
  for (const search of ["?card=secrets", "?card=secrets:prj_2"]) expect(cardIn(search, "prj_1")).toEqual(["secrets", "prj_1"]);
  for (const search of ["", "?card=redis", "?card=constructor:x", "?card=toString:x"]) expect(cardAsks(...cardIn(search, "prj_1")), search).toEqual([]);
});
