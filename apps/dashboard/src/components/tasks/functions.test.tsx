import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { confirmAction } from "@/components/confirm-dialog";
import { OpenCard } from "@/components/resource/open";
import { OpenTasks } from "@/components/resource/tasks/data";
import { Settings } from "@/components/resource/tasks/settings";
import { ApiError, call, callQuiet } from "@/lib/roll-api";

vi.mock("@/lib/roll-api", async (whole) => ({ ...(await whole<object>()), call: vi.fn(), callQuiet: vi.fn() }));
vi.mock("@/components/confirm-dialog", async (whole) => ({ ...(await whole<object>()), confirmAction: vi.fn() }));
vi.mock("@/components/resource/who-can", async (whole) => ({ ...(await whole<object>()), WhoCan: () => null, AppsThatCan: () => null, KeysThatCan: () => null }));
vi.mock("@/components/resource/address", async (whole) => ({ ...(await whole<object>()), usePageAddress: () => ({ asked: {}, go: () => {}, link: () => "#" }) }));

/** A copy of an app (staging's) says the same id. */
it("asks before an app that's at another address moves, says what goes, and only a yes moves it", async () => {
  Element.prototype.scrollTo = () => {};
  vi.mocked(callQuiet).mockResolvedValue([]);
  const url = "https://staging.example.com/api/roll";
  const elsewhere = { code: "app_elsewhere", id: "shop", from: "https://shop.example.com", to: "https://staging.example.com", functions: ["refund"], schedules: [{ function: "report", cron: "0 3 * * *" }] };
  vi.mocked(call).mockImplementation(async (_, __, body) => {
    if ((body as { move?: boolean }).move) return { id: "shop", url, functions: [], synced_at: 0 };
    throw new ApiError("shop is at another address", 409, "app_elsewhere", elsewhere);
  });
  const again = async () => {};
  const tasks = { base: "/v1/tasks", fns: [], busy: null, functions: { value: [], again }, schedules: { value: [], again } };
  render(
    <OpenCard value={{ card: { ref: "default", name: "Tasks" }, can: { change: true, manage: false, contents: true }, usedBy: [], close: () => {} } as never}>
      <OpenTasks value={tasks as never}>
        <Settings />
      </OpenTasks>
    </OpenCard>,
  );
  const add = async () => {
    const field = screen.getByPlaceholderText("https://my-app.example.com/api/tasks");
    await act(async () => void fireEvent.submit(field.closest("form")!));
  };
  const sent = () => vi.mocked(call).mock.calls.flatMap(([method, , body]) => (method === "POST" ? [body] : []));

  vi.mocked(confirmAction).mockResolvedValue(false);
  fireEvent.click(await screen.findByRole("button", { name: "Add an app" }));
  fireEvent.change(screen.getByPlaceholderText("https://my-app.example.com/api/tasks"), { target: { value: url } });
  await add();
  await waitFor(() => expect(confirmAction).toHaveBeenCalledTimes(1));
  const [said, how] = vi.mocked(confirmAction).mock.calls[0]!;
  expect(said).toMatch(/^shop is at shop\.example\.com today\. Move it to staging\.example\.com\?.*This schedule goes: report \(.*It doesn't have refund, so that stops/);
  expect(how).toMatchObject({ danger: true });
  expect(sent()).toEqual([{ url, move: false }]);
  // A no leaves what was typed, to change or to add again.
  expect(await screen.findByPlaceholderText("https://my-app.example.com/api/tasks")).toHaveValue(url);

  vi.mocked(confirmAction).mockResolvedValue(true);
  await add();
  await waitFor(() => expect(sent()).toEqual([{ url, move: false }, { url, move: false }, { url, move: true }]));
});
