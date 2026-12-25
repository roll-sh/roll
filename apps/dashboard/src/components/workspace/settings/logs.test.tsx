import { readFileSync } from "node:fs";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { appsApi, type DrainStop, type LogDrain, type Service } from "@/lib/apps-api";
import { forgetKnown } from "@/lib/known";
import { ApiError } from "@/lib/roll-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import type { Address } from "../../resource/address";
import type { May } from "../may";
import { useKept } from "../../resource/settings";
import { read, sources } from "./drains";
import { Logs } from "./logs";

const drain = (host: string, more: Partial<LogDrain> = {}): LogDrain => ({ id: "lgd_1", project: "prj", host, created_at: 1, sources: ["runtime"], environments: [], services: [], previews: false, headers: [], format: "ndjson", ...more });
const list = vi.hoisted(() => ({ now: [] as unknown[] }));
vi.mock("@/lib/roll-api", async (orig) => ({ ...(await orig<typeof import("@/lib/roll-api")>()), call: async () => list.now }));
vi.mock("@/lib/apps-api", async (orig) => {
  const real = await orig<typeof import("@/lib/apps-api")>();
  return { ...real, appsApi: { ...real.appsApi, addDrain: vi.fn(), updateDrain: vi.fn(), moveDrain: vi.fn(), testDrain: vi.fn(), removeDrain: vi.fn() } };
});

/** What's in the project, once that's read. */
const store = vi.hoisted(() => ({ now: undefined as unknown as { inventory: Map<string, { kind: string; ref: string }>; [k: string]: unknown } }));
const known = (all: { kind: string; ref: string }[]) => ({ status: "ready", kinds: new Set(["search", "bucket"]), unread: new Set(), inventory: new Map(all.map((x) => [`${x.kind}:${x.ref}`, x])) });
vi.mock("@/lib/workspace-store", async (orig) => ({ ...(await orig<typeof import("@/lib/workspace-store")>()), useWorkspace: () => store.now }));

const apps = [{ id: "svc_web", name: "web", environments: [{ name: "production" }] }] as unknown as Service[];
function Section({ rights }: { rights?: May }) {
  const kept = useKept();
  return (
    <>
      <Logs project={{ id: "prj", name: "shop", resources: [...store.now.inventory.values()] } as unknown as WorkspaceProject} may kept={kept} address={{} as Address} services={apps} rights={rights} />
      {kept.kept && <p>{kept.kept.say}</p>}
      {kept.kept?.failed && <button onClick={kept.kept.undo}>Try again</button>}
    </>
  );
}
const press = (name: string | RegExp) => fireEvent.click(screen.getByRole("button", { name }));
beforeEach(() => {
  forgetKnown();
  vi.clearAllMocks();
  list.now = [];
  store.now = known([]);
});

it("has a word for everything the server can send", () => {
  const rust = readFileSync("../../crates/apps-control/src/model.rs", "utf8");
  const all = /const DRAIN_SOURCES: [^=]*= \[([^\]]*)\]/.exec(rust)![1];
  expect(sources.map(([s]) => s)).toEqual([...all.matchAll(/"([^"]+)"/g)].map((m) => m[1]));
});

it("reads what was pasted as what it is", () => {
  expect(read("logs5.papertrailapp.com:12345")).toMatchObject({ url: "syslog+tls://logs5.papertrailapp.com:12345", way: "syslog" });
  expect(read("collector.acme.dev/v1/logs/")).toMatchObject({ url: "https://collector.acme.dev/v1/logs", way: "otlp" });
  expect(read("https://my-logs.s3.eu-west-1.amazonaws.com/app")).toMatchObject({ url: "https://s3.eu-west-1.amazonaws.com/my-logs/app", way: "s3" });
  expect(read("https://s3.eu-west-1.amazonaws.com/my-logs")).toMatchObject({ url: "https://s3.eu-west-1.amazonaws.com/my-logs", way: "s3" });
  expect(read("nothing")).toBeUndefined();
  // Datadog's own pages, by its sites. Its intake is what it is.
  expect(read("https://app.datadoghq.com/logs?query=x")).toMatchObject({ url: "https://http-intake.logs.datadoghq.com/api/v2/logs", moved: "Datadog" });
  expect(read("us5.datadoghq.com")).toMatchObject({ url: "https://http-intake.logs.us5.datadoghq.com/api/v2/logs" });
  expect(read("app.datadoghq.eu")).toMatchObject({ url: "https://http-intake.logs.datadoghq.eu/api/v2/logs" });
  expect(read("https://http-intake.logs.datadoghq.com/api/v2/logs")).toEqual({ url: "https://http-intake.logs.datadoghq.com/api/v2/logs", host: "http-intake.logs.datadoghq.com", way: "ndjson" });
  // The way each takes, whichever of its addresses it is.
  expect(read("https://ui.eu1.honeycomb.io/acme/environments")).toEqual({ url: "https://api.eu1.honeycomb.io/v1/logs", host: "api.eu1.honeycomb.io", way: "otlp", moved: "Honeycomb" });
  expect(read("api.honeycomb.io")).toEqual({ url: "https://api.honeycomb.io/v1/logs", host: "api.honeycomb.io", way: "otlp" });
  expect(read("https://s1.eu-nbg-2.betterstackdata.com/v1/logs")).toMatchObject({ url: "https://s1.eu-nbg-2.betterstackdata.com", way: "ndjson" });
});

it("says in its own words what's empty", async () => {
  render(<Section />);
  fireEvent.click(await screen.findByRole("button", { name: "Send a copy somewhere" }));
  press("Add");
  expect(await screen.findByText("“The address” can't be empty")).toBeTruthy();
  expect(document.activeElement).toBe(screen.getByRole("textbox", { name: "The address" }));
  expect(appsApi.addDrain).not.toHaveBeenCalled();
});

it("asks a known service only for its key, and sends it in the header that one reads", async () => {
  render(<Section />);
  fireEvent.click(await screen.findByRole("button", { name: "Send a copy somewhere" }));
  fireEvent.input(screen.getByRole("textbox", { name: "The address" }), { target: { value: "ui.honeycomb.io/acme" } });
  fireEvent.input(screen.getByLabelText("Honeycomb's key"), { target: { value: "k3y" } });
  vi.mocked(appsApi.addDrain).mockResolvedValueOnce({ ...drain("api.honeycomb.io", { format: "otlp", headers: ["x-honeycomb-team"] }), secret: "whsec_1" });
  press("Add");
  await waitFor(() => expect(appsApi.addDrain).toHaveBeenCalledWith("prj", { url: "https://api.honeycomb.io/v1/logs", format: "otlp", headers: { "x-honeycomb-team": "k3y" } }));
  // It opens, for a test. Honeycomb checks no signature, so its secret is nothing to keep.
  vi.mocked(appsApi.testDrain).mockResolvedValueOnce({ ok: false, code: 403, error: null });
  fireEvent.click(await screen.findByRole("button", { name: "Send a test" }));
  expect(await screen.findByText("The test didn't arrive. It answered 403")).toBeTruthy();
  expect(screen.queryByText("whsec_1")).toBeNull();
});

it("says when a service doesn't take what roll sends, and offers no key for it", async () => {
  render(<Section />);
  fireEvent.click(await screen.findByRole("button", { name: "Send a copy somewhere" }));
  fireEvent.input(screen.getByRole("textbox", { name: "The address" }), { target: { value: "https://log-api.newrelic.com/log/v1" } });
  expect(screen.getByText(/^New Relic doesn't say that it takes logs the way roll sends them/)).toBeTruthy();
  expect(screen.queryByLabelText("New Relic's key")).toBeNull();
});

/** One into a search that stopped: narrowed, with what an app writes and its requests, without how busy the apps are. */
const stopped = (why: string, more: Partial<LogDrain> = {}) => drain("logs.roll.sh", { format: "search", cluster: "srch_1", headers: ["x-roll-own"], sources: ["runtime", "http"], environments: ["production"], services: ["svc_web", "svc_gone"], metrics: false, stopped: why as DrainStop, ...more });
const searches = (...names: string[]) => names.map((name, i) => ({ kind: "search", ref: `srch_${i + 1}`, name, sub: "Elasticsearch 9" }));
const goesOn = /If it comes back to this project, sending goes on by itself/;

it("says why one stopped, that it goes on by itself only where that can be, and offers nothing that's for one that goes", async () => {
  store.now = known(searches("logs"));
  for (const [why, short, long, back] of [
    ["elsewhere", "another project has it", "belongs to another project now", true],
    ["off_canvas", "it left the project", "isn't in this project any more", true],
    ["gone", "it's gone", "isn't there any more", false],
    // What whoever doesn't see the other project is told, and what a page says that's older than the reason.
    ["not_ours", "not this project's any more", "isn't this project's any more", true],
    ["paused", "not this project's any more", "isn't this project's any more", true],
  ] as const) {
    list.now = [stopped(why)];
    forgetKnown();
    const { unmount } = render(<Section />);
    // Nobody has to open it for that.
    expect((await screen.findByText(new RegExp(`^The search logs ${long}\\. Nothing is sent to it\\.`))).textContent!.match(goesOn) !== null).toBe(back);
    for (const name of ["Send a test", /^What's sent/]) expect(screen.queryByRole("button", { name })).toBeNull();
    expect(screen.queryByRole("switch")).toBeNull();
    expect(screen.getByRole("button", { name: "Stop for good" })).toBeTruthy();
    // That one is still on the canvas, and no place to send it.
    expect(screen.getByText("Add another search to this project, and it can go there.")).toBeTruthy();
    press("logs");
    expect(screen.getByRole("button", { name: new RegExp(`^logs.*Stopped, ${short}`) })).toBeTruthy();
    unmount();
  }
  // Nobody here can know what an id is.
  store.now = known([]);
  list.now = [stopped("elsewhere")];
  forgetKnown();
  render(<Section />);
  expect(await screen.findByText(/^The search it went into belongs to another project now\./)).toBeTruthy();
});

it("sends one that stopped to another search with everything it was set to, and says so when it goes somewhere already", async () => {
  store.now = known(searches("logs", "events"));
  list.now = [stopped("elsewhere", { retention_days: 7 })];
  render(<Section />);
  expect(await screen.findByText("With the same settings. What arrived so far stays where it is.")).toBeTruthy();
  vi.mocked(appsApi.moveDrain).mockRejectedValueOnce(new ApiError("Whether the drain stopped couldn't be asked (timeout). Nothing was changed: try again in a moment.", 503));
  press("Send it to events");
  expect(await screen.findByText("Not saved. roll couldn't ask whether it's still stopped, so nothing changed.")).toBeTruthy();
  vi.mocked(appsApi.moveDrain).mockResolvedValueOnce(stopped("", { cluster: "srch_2", stopped: undefined, stream: "logs-roll.apps-1", retention_days: 30 }));
  press("Try again");
  // It opens, for a test, and says how long that one keeps them: a stream that was there already has its own days.
  expect(await screen.findByRole("button", { name: "Send a test" })).toBeTruthy();
  expect(screen.getByText("It goes to events from now on")).toBeTruthy();
  expect(document.body.textContent).toContain("kept for 30 days");
  expect(vi.mocked(appsApi.moveDrain).mock.calls).toEqual([["prj", "lgd_1", { search: "srch_2" }], ["prj", "lgd_1", { search: "srch_2" }]]);
  for (const other of [appsApi.addDrain, appsApi.removeDrain]) expect(other).not.toHaveBeenCalled();
});

it("shows where one goes that came back while somebody was about to send it elsewhere", async () => {
  store.now = known(searches("logs", "events"));
  list.now = [stopped("off_canvas")];
  render(<Section />);
  const send = await screen.findByRole("button", { name: "Send it to events" });
  list.now = [stopped("", { stopped: undefined })];
  vi.mocked(appsApi.moveDrain).mockRejectedValueOnce(new ApiError("this drain is still sent to: only one that stopped goes somewhere else", 409));
  fireEvent.click(send);
  expect(await screen.findByText("It goes to logs already, so nothing changed")).toBeTruthy();
  expect(screen.getByRole("button", { name: "Send a test" })).toBeTruthy();
});

it("offers only what whoever looks may write to", async () => {
  store.now = known(searches("logs", "events"));
  list.now = [stopped("elsewhere")];
  render(<Section rights={{ arranges: true, on: () => false } as unknown as May} />);
  expect(await screen.findByRole("button", { name: "Stop for good" })).toBeTruthy();
  expect(screen.queryByText("Send it somewhere else")).toBeNull();
});

it("doesn't send every app's logs in place of one's that's deleted", async () => {
  store.now = known(searches("logs", "events"));
  list.now = [stopped("gone", { services: ["svc_gone"] })];
  render(<Section />);
  expect(await screen.findByText("Every app it was for is deleted. Stop it for good, and send a new copy.")).toBeTruthy();
  expect(screen.queryByRole("button", { name: "Send it to events" })).toBeNull();
});

it("says how many lines one never got", async () => {
  list.now = [drain("logs.acme.dev", { dropped: { lines: 1240, at: Date.now() - 180_000 } })];
  render(<Section />);
  fireEvent.click(await screen.findByRole("button", { name: /^logs\.acme\.dev.*Some lines didn't get there/ }));
  expect(screen.getByText("1,240 lines didn't get there, the last ones 3m ago.")).toBeTruthy();
});

it("changes what one is sent without its headers, or an app of it that's gone", async () => {
  list.now = [drain("logs.acme.dev", { headers: ["Authorization"], services: ["svc_gone"], environments: ["production"] })];
  render(<Section />);
  fireEvent.click(await screen.findByRole("button", { name: /^logs\.acme\.dev/ }));
  fireEvent.click(screen.getByRole("button", { name: /^What's sent/ }));
  fireEvent.click(await screen.findByRole("menuitemcheckbox", { name: "Requests" }));
  vi.mocked(appsApi.updateDrain).mockImplementation(async (_, __, to) => ({ ...(list.now[0] as LogDrain), ...to }) as LogDrain);
  fireEvent.keyDown(screen.getByRole("menu"), { key: "Escape" });
  // An address or a key would be lost with it, and a deleted app is refused.
  await waitFor(() => expect(appsApi.updateDrain).toHaveBeenCalledWith("prj", "lgd_1", { sources: ["runtime", "http"] }));
  fireEvent.click(screen.getByRole("button", { name: /^Which apps/ }));
  fireEvent.click(await screen.findByRole("menuitemcheckbox", { name: "web" }));
  fireEvent.keyDown(screen.getByRole("menu"), { key: "Escape" });
  await waitFor(() => expect(appsApi.updateDrain).toHaveBeenLastCalledWith("prj", "lgd_1", { services: ["svc_web"] }));
});
