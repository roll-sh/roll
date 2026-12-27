import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { previewsApi, type Preview, type PreviewFlow } from "@/lib/previews-api";
import { FlowResults, Flows, MakeFlow } from "./preview-flows";

vi.mock("@/lib/previews-api", async (orig) => {
  const real = await orig<typeof import("@/lib/previews-api")>();
  return { ...real, previewsApi: { ...real.previewsApi, makeFlow: vi.fn(), importFlow: vi.fn(), list: vi.fn(), flows: vi.fn(), flow: vi.fn(), updateFlow: vi.fn(), get: vi.fn() } };
});

const SESSION = `pvs_${"a".repeat(24)}`;
const EMAIL = 'input[name="email"]';
const flow: PreviewFlow = {
  id: "pvf_1",
  name: "checkout",
  page: "/checkout",
  steps: [{ click: "#add" }, { type: [EMAIL, null] }, { press: [EMAIL, "Enter"] }, "shot"],
  recorded: [{ click: "#add" }, { type: [EMAIL, null] }, { press: [EMAIL, "Enter"] }, "shot"],
  from: { preview: "pv_1", session: SESSION },
  by: "ada",
  at: Date.now(),
  changed_by: null,
  changed_at: null,
  version: 1,
  to_give: 1,
  last_run: null,
};

/** "Make a flow from this" under a session's replay makes it on the server and says what's left
 * to give; in the settings, the flow's typed value is given and saved within its recording's
 * steps, at the version read. */
it("makes a flow from a replay, then gives its typed value", async () => {
  vi.mocked(previewsApi.makeFlow).mockResolvedValue({ flow, said: ["1 typed value to give: roll never keeps what was typed"] });
  render(<MakeFlow projectId="prj_1" from={{ preview: "pv_1", session: SESSION }} />);
  await userEvent.type(screen.getByRole("textbox", { name: "Flow name" }), "checkout");
  await userEvent.click(screen.getByRole("button", { name: "Make a flow from this" }));
  expect(previewsApi.makeFlow).toHaveBeenCalledWith("prj_1", "checkout", { preview: "pv_1", session: SESSION });
  expect(await screen.findByRole("status")).toHaveTextContent("3 steps; 1 typed value to give");

  vi.mocked(previewsApi.flows).mockResolvedValue({ flows: [flow], log: [] });
  vi.mocked(previewsApi.flow).mockResolvedValue({ flow });
  vi.mocked(previewsApi.updateFlow).mockResolvedValue({ flow: { ...flow, steps: [flow.steps[0], { type: [EMAIL, "ada@example.com"] }, flow.steps[2], "shot"], to_give: 0, version: 2 } });
  render(<Flows projectId="prj_1" />);
  await userEvent.click(await screen.findByRole("button", { name: /checkout.*1 to give/ }));
  await userEvent.type(await screen.findByRole("textbox", { name: `Value typed into ${EMAIL}` }), "ada@example.com");
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  expect(previewsApi.updateFlow).toHaveBeenCalledWith("prj_1", "pvf_1", { steps: [{ click: "#add" }, { type: [EMAIL, "ada@example.com"] }, { press: [EMAIL, "Enter"] }, "shot"], version: 1 });
  expect(await screen.findByRole("button", { name: /checkout.*3 steps/ })).not.toHaveTextContent("to give");
});

/** A flow that couldn't run on a copy of the data says so in the list, and why: what it wrote
 * stayed in the preview's own data. One that passed on its second try says so, and how often it
 * was flaky lately. */
it("says when a flow ran on the preview's own data, and when it was flaky", async () => {
  const ran = { preview: "pv_1", head: "cs_abcdef1", at: Date.now(), checkpoints: [{ page: "flow:checkout.1" }] };
  vi.mocked(previewsApi.flows).mockResolvedValue({
    flows: [
      { ...flow, id: "pvf_own", name: "checkout", last_run: { ...ran, on_copy: false, own_data: "queue:jobs can't be copied" } },
      { ...flow, id: "pvf_copy", name: "signup", last_run: { ...ran, on_copy: true, retried: { step: 2, why: "its 20 s were up" }, recent: ["passed", "flaky", "passed", "flaky"], recent_changes: ["flaky"] } },
    ],
    log: [],
  });
  render(<Flows projectId="prj_1" />);
  expect(await screen.findByRole("note")).toHaveTextContent("Ran on the preview's own data, so what it wrote stays there: queue:jobs can't be copied.");
  expect(screen.getAllByRole("note")).toHaveLength(1);
  expect(screen.getByRole("button", { name: /signup/ })).toHaveTextContent("on a copy of the data, passed on its second try · flaky in 2 of its last 4 runs on main · flaky in 1 of its last 1 run on changes");
  expect(screen.getByText("Its first try failed at step 2: its 20 s were up")).toBeVisible();
});

/** A flow whose last run failed says where in the list and at its step in the editor; a check
 * added after a step is saved in its place among the recorded steps. */
it("shows where a flow failed, and adds a check after a step", async () => {
  const failed = { ...flow, to_give: 0, steps: [{ click: "#add" }, "shot"] as PreviewFlow["steps"], last_run: { preview: "pv_1", head: "cs_abcdef1", at: Date.now(), failed: { step: 1, why: "click #add: nothing matched" }, checkpoints: [{ page: "flow:checkout.1", step: "click #add: nothing matched" }] } };
  vi.mocked(previewsApi.flows).mockResolvedValue({ flows: [failed], log: [] });
  vi.mocked(previewsApi.flow).mockResolvedValue({ flow: failed });
  vi.mocked(previewsApi.updateFlow).mockResolvedValue({ flow: { ...failed, version: 2 } });
  render(<Flows projectId="prj_1" />);
  const row = await screen.findByRole("button", { name: /checkout/ });
  expect(row).toHaveTextContent("failed at step 1");
  expect(screen.getByText("click #add: nothing matched")).toBeVisible();
  await userEvent.click(row);
  expect(await screen.findByRole("note")).toHaveTextContent("Its last run failed here (step 1): click #add: nothing matched");
  await userEvent.click(screen.getByRole("button", { name: "Add a check after click #add" }));
  await userEvent.selectOptions(screen.getByRole("combobox", { name: "What the check looks for" }), "URL path is");
  await userEvent.type(screen.getByRole("textbox", { name: "The check's path" }), "/orders");
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  expect(previewsApi.updateFlow).toHaveBeenCalledWith("prj_1", "pvf_1", { steps: [{ click: "#add" }, { path: "/orders" }, "shot"], version: 1 });
});

/** "Export as Playwright test" in an opened flow saves `<name>.spec.ts` with the address of the
 * service it was recorded on and that service's sign-in first; the value its editor reads in the
 * clear isn't in the file, only the variable it's read from. */
it("exports a flow as a Playwright test without its given value", async () => {
  const given = { ...flow, to_give: 0, from: { ...flow.from, service: "admin" }, steps: [{ click: "#add" }, { type: [EMAIL, "ada@example.com"] }, "shot"] as PreviewFlow["steps"] };
  vi.mocked(previewsApi.flows).mockResolvedValue({ flows: [{ ...given, steps: [{ click: "#add" }, { type: [EMAIL, { set: true }] }, "shot"] }], log: [] });
  vi.mocked(previewsApi.flow).mockResolvedValue({ flow: given });
  vi.mocked(previewsApi.get).mockResolvedValue({ services: [{ name: "web", url: "https://web.pv.example" }, { name: "admin", url: "https://admin.pv.example", share_url: "https://admin.pv.example/?t=secret-token" }] } as Preview);
  const saved: Blob[] = [];
  const createObjectURL = vi.fn((b: Blob) => (saved.push(b), "blob:spec"));
  Object.assign(URL, { createObjectURL, revokeObjectURL: vi.fn() });
  const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
  const signIns = { login: { page: "/login", steps: [{ click: "#web-only" }] }, logins: { admin: { page: "/admin/login", steps: [{ type: ["#password", "$ADMIN_PASSWORD"] as [string, string] }] } } };
  render(<Flows projectId="prj_1" signIns={signIns} />);
  await userEvent.click(await screen.findByRole("button", { name: /checkout/ }));
  await userEvent.click(await screen.findByRole("button", { name: "Export as Playwright test" }));
  await vi.waitFor(() => expect(click).toHaveBeenCalled());
  expect((click.mock.contexts[0] as HTMLAnchorElement).download).toBe("checkout.spec.ts");
  const spec = await saved[0].text();
  expect(previewsApi.get).toHaveBeenCalledWith("pv_1");
  expect(spec).toContain('process.env.BASE_URL ?? "https://admin.pv.example"');
  expect(spec).not.toContain("secret-token");
  expect(spec).toContain('await page.goto(new URL("/admin/login", BASE_URL).href);');
  expect(spec).toContain("fill(process.env.ADMIN_PASSWORD");
  expect(spec).not.toContain("#web-only");
  expect(spec).toContain("fill(process.env.CHECKOUT_EMAIL");
  expect(spec).not.toContain("ada@example.com");
  click.mockRestore();
});

/** A change's flows say which failed (the change's, red), in which engine when not Chromium,
 * which fail the same way on main (broken there, holding nothing) and which passed only on a
 * second try (flaky, holding nothing); all passing says nothing. */
it("tells a change's failed flow from one broken on main", () => {
  const { rerender } = render(
    <FlowResults
      branch="main"
      flows={[
        { name: "checkout", state: "failed", step: 3, why: 'text "Order placed" isn\'t on the page' },
        { name: "search", state: "broken_on_main", step: 1, why: "click #q: nothing matched" },
        { name: "signup", state: "passed" },
        { name: "cart", state: "flaky", retried: "step 2: its 20 s were up", steady_on_main: 7 },
        { name: "pay", state: "failed", step: 2, why: "its 20 s were up", retried: "step 2: its 20 s were up" },
        { name: "checkout", engine: "firefox", state: "failed", step: 1, why: "click #add: nothing matched" },
        // As who may not read why gets one.
        { name: "refund", state: "failed", step: 4 },
      ]}
    />,
  );
  const lines = screen.getAllByRole("listitem");
  expect(lines[0]).toHaveTextContent('checkout flow failed at step 3: text "Order placed" isn\'t on the page');
  expect(lines[1]).toHaveTextContent("search flow is broken on main: it fails the same way there (step 1: click #q: nothing matched), so it isn't this change's and holds nothing");
  expect(lines[2]).toHaveTextContent("signup flow passed");
  expect(lines[3]).toHaveTextContent("cart flow passed on its second try, so it's flaky and holds nothing (its first try failed on timing at step 2: its 20 s were up); main's last 7 runs of these steps never needed a second, so this change may have made it slower");
  expect(lines[4]).toHaveTextContent("pay flow failed twice at step 2: its 20 s were up");
  expect(lines[5]).toHaveTextContent("checkout flow in Firefox failed at step 1: click #add: nothing matched");
  expect(lines[6]).toHaveTextContent(/^refund flow failed at step 4$/);
  rerender(<FlowResults branch="main" flows={[{ name: "signup", state: "passed" }]} />);
  expect(screen.queryByRole("list", { name: "Flows" })).toBeNull();
  // One that stops at a sign-in on main too needs one, on its service; one in quarantine in an
  // engine says so and why; an engine that didn't run this push says which and why.
  rerender(
    <FlowResults
      branch="main"
      missed={[{ engine: "webkit", why: "out_of_time" }]}
      flows={[
        { name: "users", state: "needs_sign_in", step: 1, why: "click #users: nothing matched", sign_in: "admin" },
        { name: "cart", engine: "firefox", state: "failed", step: 2, why: "click #pay: nothing matched", quarantined: { flaky: 3, runs: 8 } },
      ]}
    />,
  );
  const said = screen.getAllByRole("listitem");
  expect(said[0]).toHaveTextContent("Flows not replayed in WebKit at this push: the flows' 10 minutes ran out first. Nothing waits on it.");
  expect(said[1]).toHaveTextContent("users flow stops at a sign-in on main too (step 1: click #users: nothing matched): admin has no sign-in for its flows");
  expect(said[2]).toHaveTextContent("cart flow in Firefox failed at step 2: click #pay: nothing matched (in quarantine in Firefox: flaky in 3 of main's last 8 runs, so it holds nothing");
  // A flow not replayed at this head is said, though it passed: whose result it keeps.
  rerender(<FlowResults branch="main" flows={[{ name: "signup", engine: "webkit-phone", state: "passed", kept_from: "cs_abcdef123" }]} />);
  expect(screen.getByRole("listitem")).toHaveTextContent("signup flow in WebKit at a phone's size passed at cs_abcd, not replayed since: nothing its run starts from changed");
  // One kept because its code isn't in the change says that instead.
  rerender(<FlowResults branch="main" flows={[{ name: "signup", state: "passed", kept_from: "cs_abcdef123", kept_why: "not_its_code" }]} />);
  expect(screen.getByRole("listitem")).toHaveTextContent("signup flow passed at cs_abcd, not replayed since: its code isn't in this change (none of the files it touches is one its flows ran on main)");
  // One replayed because main's replay kept no coverage of it says why, though it passed.
  rerender(<FlowResults branch="main" flows={[{ name: "signup", state: "passed", replayed_why: "worker_ended" }]} />);
  expect(screen.getByRole("listitem")).toHaveTextContent("signup flow passed (replayed: a worker ended before roll could take its coverage, so main's replay of it kept no coverage)");
});

/** The list says where each flow runs and how many of the project's 200 checkpoints its flows take;
 * at the budget, the editor refuses a checkpoint more before anything is sent. */
it("shows each flow's service and refuses a checkpoint past the project's 200", async () => {
  const five: PreviewFlow["steps"] = [{ click: "#a" }, "shot", { click: "#b" }, "shot", { click: "#c" }, "shot", { click: "#d" }, "shot", { scroll: 400 }, "shot"];
  const full = Array.from({ length: 39 }, (_, n) => ({ ...flow, id: `pvf_${n}`, name: `flow-${n}`, to_give: 0, steps: five, from: { preview: "pv_1", service: "admin" } }));
  const two: PreviewFlow["steps"] = [{ click: "#a" }, "shot", { click: "#b" }, "shot", { click: "#c" }, { click: "#d" }, { scroll: 400 }];
  const extra = { ...flow, id: "pvf_extra", name: "extra", to_give: 0, steps: two };
  const short = { ...flow, id: "pvf_short", name: "short", to_give: 0, steps: two };
  vi.mocked(previewsApi.flows).mockResolvedValue({ flows: [...full, extra, short], log: [] });
  vi.mocked(previewsApi.flow).mockResolvedValue({ flow: short });
  vi.mocked(previewsApi.updateFlow).mockClear();
  render(<Flows projectId="prj_1" />);
  expect(await screen.findByText("199 of 200 checkpoints")).toBeVisible();
  expect(screen.getByRole("button", { name: /flow-0/ })).toHaveTextContent("admin:/checkout");
  await userEvent.click(screen.getByRole("button", { name: /short/ }));
  // One checkpoint more fits; then the project is at its 200 and the next is refused, though the
  // flow itself takes 5.
  const boxes = await screen.findAllByRole("checkbox", { name: "checkpoint" });
  await userEvent.click(boxes[2]);
  const unchecked = screen.getAllByRole("checkbox", { name: "checkpoint" }).filter((b) => !(b as HTMLInputElement).checked);
  expect(unchecked).toHaveLength(2);
  expect(unchecked.every((b) => (b as HTMLInputElement).disabled)).toBe(true);
  expect(screen.getByText(/take 200 checkpoints in all, and its other flows have 197/)).toBeVisible();
  expect(screen.getByRole("button", { name: "Save" })).toBeEnabled();
});

/** A project holds up to 100 flows: the failing ones come first (the count in the header), and
 *  past eight a search finds one by its name or page. */
it("lists failing flows first, and finds a flow among many", async () => {
  const ran = { preview: "pv_1", head: "cs_abcdef1", at: Date.now(), checkpoints: [] };
  const many: PreviewFlow[] = Array.from({ length: 10 }, (_, i) => ({ ...flow, id: `pvf_${i}`, name: `flow-${i}`, page: `/page-${i}`, last_run: { ...ran } }));
  many[7] = { ...many[7], name: "checkout", page: "/cart", last_run: { ...ran, failed: { step: 2, why: "its 20 s were up" } } };
  vi.mocked(previewsApi.flows).mockResolvedValue({ flows: many, log: [] });
  render(<Flows projectId="prj_1" />);
  const rows = await screen.findAllByRole("button", { name: /flow-|checkout/ });
  expect(rows[0]).toHaveTextContent("checkout");
  expect(screen.getByText("1 failing")).toBeInTheDocument();
  await userEvent.type(screen.getByRole("textbox", { name: "Find a flow" }), "page-3");
  expect(screen.getAllByRole("button", { name: /flow-|checkout/ }).map((b) => b.textContent)).toEqual([expect.stringContaining("flow-3")]);
});

/** "Import a Playwright test" reads a pasted spec in the browser, says what it didn't import, and
 * makes the flow on the service picked, a `process.env` value given as the preview's `$X`. */
it("imports a Playwright test as a flow", async () => {
  vi.mocked(previewsApi.flows).mockResolvedValue({ flows: [], log: [] });
  vi.mocked(previewsApi.list).mockResolvedValue([{ repo: "shop", trusted: true, services: [{ name: "web" }] }, { repo: "fork", trusted: false, services: [{ name: "evil" }] }] as unknown as Preview[]);
  vi.mocked(previewsApi.importFlow).mockResolvedValue({ flow: { ...flow, name: "signup", from: { preview: "pv_1", repo: "shop", service: "web", spec: "x.spec.ts" } }, said: [] });
  render(<Flows projectId="prj_1" />);
  await userEvent.click(await screen.findByRole("button", { name: "Import a Playwright test" }));
  const spec = 'test("Sign up", async ({ page }) => {\n  await page.goto("/signup");\n  await page.getByRole("button").click();\n  await page.fill("#email", process.env.SIGNUP_EMAIL!);\n  await expect(page).toHaveScreenshot();\n});';
  await userEvent.click(await screen.findByRole("textbox", { name: "The Playwright test" }));
  await userEvent.paste(spec);
  expect(screen.getByText("Not imported (1)")).toBeInTheDocument();
  expect(screen.getByRole("textbox", { name: "Value typed into #email" })).toHaveValue("$SIGNUP_EMAIL");
  expect(screen.queryByRole("option", { name: "evil" })).toBeNull();
  await userEvent.selectOptions(await screen.findByRole("combobox", { name: "Runs on" }), "web");
  await userEvent.click(screen.getByRole("button", { name: "Import" }));
  expect(previewsApi.importFlow).toHaveBeenCalledWith("prj_1", { name: "sign-up", repo: "shop", service: "web", page: "/signup", steps: [{ type: ["#email", null] }, "shot"], given: { "1": "$SIGNUP_EMAIL" } });
  expect(await screen.findByRole("button", { name: /signup/ })).toBeInTheDocument();
});
