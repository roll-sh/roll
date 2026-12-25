import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { ConfirmHost } from "@/components/confirm-dialog";
import { appsApi } from "@/lib/apps-api";
import { deployFunction } from "@/lib/apps-function";
import { Code } from "./code-place";
import type { Deploy } from "./data";
import type { Desk } from "./desk";

vi.mock("@/lib/apps-function", async (original) => ({ ...(await original<object>()), deployFunction: vi.fn() }));

const dep = (id: string, actor: string) => ({ id, actor, trigger: "upload", status: "active", created_at: Date.now(), finished_at: Date.now(), message: "", ready_ms: 1 }) as Deploy;
/** The page as it last heard, which is before maya's deploy. */
const desk = {
  app: { id: "svc_1", name: "production", at: "svc_1/production", acting: null, env: { value: { state: "running", active: { id: "dep_1" }, instances: [] } }, service: { value: { run: { type: "cron" }, environments: [{ name: "production" }] } }, deploys: { value: [dep("dep_1", "usr_me")] }, act: (_: string, __: string, run: () => Promise<unknown>) => run() },
  rights: { deploy: true },
  me: "usr_me",
  who: () => ({ name: "maya" }),
  visit: () => {},
  press: () => {},
} as unknown as Desk;

beforeEach(() => {
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  vi.spyOn(appsApi, "functionFiles").mockResolvedValue({ files: [{ path: "index.ts", text: "1" }], deployment: "dep_1" });
  vi.spyOn(appsApi, "readLogs").mockResolvedValue({ lines: [], truncated: false } as never);
});

it("never puts one's code over what somebody else deployed meanwhile without asking", async () => {
  vi.spyOn(appsApi, "deploys").mockResolvedValue([dep("dep_2", "usr_maya"), dep("dep_1", "usr_me")] as never);
  const sent = vi.mocked(deployFunction).mockResolvedValue({ deployment: { id: "dep_3" } as never, files: [{ path: "index.ts", text: "2" }] });
  render(<><Code desk={desk} /><ConfirmHost /></>);
  const editor = await screen.findByLabelText("index.ts", { selector: "textarea" });
  fireEvent.change(editor, { target: { value: "2" } });
  fireEvent.keyDown(editor, { key: "s", metaKey: true });
  expect(await screen.findByText(/over the ones maya deployed/)).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  await waitFor(() => expect(screen.queryByText(/over the ones maya deployed/)).toBeNull());
  expect(sent).not.toHaveBeenCalled();
  expect((editor as HTMLTextAreaElement).value).toBe("2");
  fireEvent.keyDown(editor, { key: "s", metaKey: true });
  fireEvent.click(await screen.findByRole("button", { name: "Deploy mine" }));
  await waitFor(() => expect(sent).toHaveBeenCalledTimes(1));
});
