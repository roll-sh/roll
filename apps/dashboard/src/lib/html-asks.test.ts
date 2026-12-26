import { afterEach, beforeEach, expect, it, vi } from "vitest";

const fetched = vi.fn(async (url: string, _init?: RequestInit) => new Response(JSON.stringify({ url, n: fetched.mock.calls.length })));
const PATH = "/v1/search/clusters/sc_1";
const PROJECTS = "/v1/workspace/projects";

/** The script the server writes in the head of a page whose route starts these reads. */
async function headOf(paths: string[], signedIn = true) {
  vi.resetModules();
  const asks: string[] | undefined = signedIn ? [] : undefined;
  const { wantedIn, asksScript } = await import("./html-asks");
  wantedIn(() => asks);
  (await import("./roll-api")).prefetchOnce(...paths);
  return asksScript("token");
}
/** The page in a browser: its head has run, and then its code comes. */
async function open(head: string, token?: string) {
  vi.resetModules();
  vi.stubGlobal("window", { addEventListener() {} });
  vi.stubGlobal("localStorage", { getItem: () => token ?? null });
  new Function(head)();
  return import("./roll-api");
}

beforeEach(() => {
  fetched.mockClear();
  vi.stubGlobal("fetch", fetched);
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it("a page opened by its address starts with what its HTML asked for, then asks itself, and never sees it after a change", async () => {
  vi.useFakeTimers();
  const head = await headOf([PATH, "/v1/search/clusters", PROJECTS]);
  expect(fetched).not.toHaveBeenCalled();
  const { call, callQuiet } = await open(head);
  expect(fetched).toHaveBeenCalledTimes(3);
  expect(fetched.mock.calls[0][1]).toMatchObject({ credentials: "include", cache: "no-store" });
  await expect(callQuiet(PATH)).resolves.toMatchObject({ n: 1 });
  await expect(callQuiet(PATH)).resolves.toMatchObject({ n: 1 });
  vi.advanceTimersByTime(3_000);
  await expect(callQuiet(PATH)).resolves.toMatchObject({ n: 4 });
  // Read a second time to go on from the live feed's place.
  await expect(callQuiet(PROJECTS)).resolves.toMatchObject({ n: 3 });
  await expect(callQuiet(PROJECTS)).resolves.toMatchObject({ n: 5 });
  await call("POST", PATH, {});
  await expect(call("GET", "/v1/search/clusters")).resolves.toMatchObject({ n: 7 });
});

it("asks again itself once somebody may see more or less than before", async () => {
  const { callQuiet } = await open(await headOf([PATH]));
  await expect(callQuiet(PATH)).resolves.toMatchObject({ n: 1 });
  (await import("./known")).forgetKnown();
  await expect(callQuiet(PATH)).resolves.toMatchObject({ n: 2 });
});

it("lets each who asked for it give up alone", async () => {
  let answer = (_: Response) => {};
  fetched.mockReturnValueOnce(new Promise((done) => (answer = done)));
  await open(await headOf([PATH]));
  const { fetchRoll } = await import("./html-asks");
  const stop = new AbortController();
  fetched.mockImplementationOnce((_, init) => Promise.reject(init?.signal?.reason));
  const url = String(fetched.mock.calls[0][0]);
  const [one, other] = [fetchRoll(url, { signal: stop.signal }), fetchRoll(url, {})];
  stop.abort(new Error("enough"));
  await expect(one).rejects.toThrow("enough");
  answer(new Response("{}"));
  expect((await other).ok).toBe(true);
});

it("asks again itself when that was refused, as before somebody signed in", async () => {
  fetched.mockResolvedValueOnce(new Response("{}", { status: 401 }));
  const { callQuiet } = await open(await headOf([PATH]));
  await expect(callQuiet(PATH)).resolves.toMatchObject({ n: 2 });
});

it("asks for nothing signed out, with a token (which only the page's code sends), or where an id leads to another route", async () => {
  expect(await headOf([PATH], false)).toBe("");
  expect(await headOf(["/v1/storage/buckets/../keys"])).toBe("");
  await open(await headOf([PATH]), "rlt_x");
  expect(fetched).not.toHaveBeenCalled();
  expect(await headOf(["/v1/apps/services/</script><script>"])).toBe("");
});
