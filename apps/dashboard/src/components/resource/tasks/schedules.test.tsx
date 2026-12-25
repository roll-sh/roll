import { Activity } from "react";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { call, callQuiet } from "@/lib/roll-api";
import { OpenCard } from "../open";
import { OpenTasks, type Schedule } from "./data";
import { OneSchedule } from "./schedules";

vi.mock("@/lib/roll-api", async (whole) => ({ ...(await whole<object>()), call: vi.fn(), callQuiet: vi.fn() }));
vi.mock("../people", async (whole) => ({ ...(await whole<object>()), AskAdmins: () => null }));
vi.mock("../address", async (whole) => ({ ...(await whole<object>()), usePageAddress: () => ({ asked: {}, go: () => {}, link: () => "#" }) }));

const s: Schedule = { id: "nightly", cron: "0 3 * * *", tz: "UTC", paused: false, own: false, coming: [], starts: { type: "message", to: "url", name: "https://example.com", has: true } };
const holds = (request: object) => vi.mocked(callQuiet).mockResolvedValue({ id: s.id, target: { type: "publish", request } });
beforeEach(() => {
  vi.mocked(callQuiet).mockReset();
  vi.mocked(call).mockReset().mockResolvedValue({});
});

/** As the frame keeps a page somebody left: there, and hidden. */
function page(contents: boolean, on = true, starts = s.starts) {
  const tasks = { base: "/t/tsk_1/v1/tasks", fns: [], busy: null, schedules: { value: [{ ...s, starts }], again: async () => {} }, act: async (_: string, __: string, work: () => Promise<unknown>) => ({ got: await work() }) };
  return (
    <Activity mode={on ? "visible" : "hidden"}>
      <OpenCard value={{ can: { change: true, manage: true, contents }, usedBy: [] } as never}>
        <OpenTasks value={tasks as never}>
          <OneSchedule id={s.id} />
        </OpenTasks>
      </OpenCard>
    </Activity>
  );
}
function open(contents: boolean) {
  const shown = render(page(contents));
  fireEvent.click(screen.getByRole("button", { name: "Change what it starts" }));
  return shown;
}
const address = () => screen.findByRole("textbox", { name: "Address" });
const save = (url: string) => {
  fireEvent.change(screen.getByRole("textbox", { name: "Address" }), { target: { value: url } });
  fireEvent.click(screen.getByRole("button", { name: "Change it" }));
};
const sent = () => waitFor(() => expect(call).toHaveBeenCalled()).then(() => vi.mocked(call).mock.lastCall);

it("changes a schedule's address and keeps the rest of what it sends, also a body that isn't text", async () => {
  const request = { url: "https://example.com/cron?key=1", body_base64: "AAEC", content_type: "image/png", headers: { "x-team": "ops" }, retries: 5 };
  holds(request);
  open(true);
  expect(callQuiet).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "Open and change it" }));
  expect(((await address()) as HTMLInputElement).value).toBe(request.url);
  save("https://example.com/v2");
  expect(await sent()).toEqual(["PATCH", "/t/tsk_1/v1/tasks/schedules/nightly", { publish: { ...request, url: "https://example.com/v2" } }]);
});

it("gives a schedule something new for who can't open what it sends, and says that nothing of it stays", async () => {
  open(false);
  expect(screen.getByText(/takes the place of all it sends now/)).toBeTruthy();
  save("https://other.example/in");
  expect((await sent())?.[2]).toEqual({ publish: { url: "https://other.example/in" } });
  expect(callQuiet).not.toHaveBeenCalled();
});

it("changes when a schedule runs and sends nothing else, so that what it starts stays as it is", async () => {
  open(true);
  const when = screen.getByRole("textbox", { name: "When, as cron" });
  fireEvent.change(when, { target: { value: "0 5 * * *" } });
  fireEvent.blur(when);
  expect(await sent()).toEqual(["PATCH", "/t/tsk_1/v1/tasks/schedules/nightly", { cron: "0 5 * * *" }]);
});

it.each(["Show what it sends", "Open and change it"])("drops contents that come after somebody left, also when they're back by then: %s", async (name) => {
  for (const back of [false, true]) {
    let answer = (_: unknown) => {};
    vi.mocked(callQuiet).mockReturnValue(new Promise((done) => (answer = done)));
    const { rerender, unmount } = open(true);
    fireEvent.click(screen.getByRole("button", { name }));
    rerender(page(true, false));
    if (back) rerender(page(true));
    await act(async () => answer({ id: s.id, target: { type: "publish", request: { url: "https://example.com/cron?key=1", body: "a customer's" } } }));
    rerender(page(true));
    // It asks again, and nothing of the late answer is there.
    expect(screen.getByRole("button", { name })).toBeEnabled();
    expect(document.body.innerHTML).not.toMatch(/key=1|a customer's/);
    unmount();
  }
});

it("keeps nothing that was opened in the form once the schedule starts something else", async () => {
  holds({ url: "https://example.com/cron?key=1", body: "a customer's" });
  const { rerender } = open(true);
  fireEvent.click(screen.getByRole("button", { name: "Open and change it" }));
  await address();
  fireEvent.click(screen.getByText("Event"));
  fireEvent.change(screen.getByPlaceholderText("user.created"), { target: { value: "night" } });
  fireEvent.click(screen.getByRole("button", { name: "Change it" }));
  expect((await sent())?.[2]).toEqual({ event: { name: "night", data: {} } });
  await act(async () => rerender(page(true, true, { type: "event", name: "night", has: false } as Schedule["starts"])));
  fireEvent.click(screen.getByText("Message"));
  expect(((await address()) as HTMLInputElement).value).toBe("");
  expect((screen.getByLabelText(/^Body/) as HTMLTextAreaElement).value).toBe("");
});
