import { readFileSync } from "node:fs";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { appsApi, type MyNotifications, type NotifyTarget, type Service } from "@/lib/apps-api";
import { forgetKnown } from "@/lib/known";
import { ApiError } from "@/lib/roll-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { useKept } from "../../resource/settings";
import { all, usual } from "./news";
import { Notifications } from "./notifications";

const target = (id: string, kind: NotifyTarget["kind"], host: string, more: Partial<NotifyTarget> = {}): NotifyTarget => ({ id, project: "prj", kind, host, events: [...usual], environments: [], services: [], previews: false, created_at: 0, ...more });
const answers = vi.hoisted(() => ({ get: (_: string): unknown => undefined }));
vi.mock("@/lib/roll-api", async (orig) => ({ ...(await orig<typeof import("@/lib/roll-api")>()), call: async (_: string, path: string) => answers.get(path) }));
vi.mock("@/lib/accounts-session", async (orig) => ({ ...(await orig<typeof import("@/lib/accounts-session")>()), useSession: () => ({ status: "signed_in", user: { id: "usr_1" } }) }));
vi.mock("@/lib/apps-api", async (orig) => {
  const real = await orig<typeof import("@/lib/apps-api")>();
  return { ...real, appsApi: { ...real.appsApi, addNotifyTarget: vi.fn(), testNotifyTarget: vi.fn(), setMyNotifications: vi.fn() } };
});

function Section() {
  const kept = useKept();
  return <Notifications project={{ id: "prj", name: "shop" } as WorkspaceProject} may kept={kept} services={[{ id: "svc", name: "api", environments: [{ name: "production" }, { name: "staging" }] } as unknown as Service]} />;
}
const me = (more: Partial<MyNotifications> = {}): MyNotifications => ({ none: false, events: [], environments: [], member: true, targets: [], project_environments: [], ...more });
const hears = (targets: NotifyTarget[] | Error, mine = me()) => {
  answers.get = (path) => {
    if (path.endsWith("/me")) return mine;
    if (path.endsWith("/deliveries")) return [];
    if (targets instanceof Error) throw targets;
    return targets;
  };
};
const press = (name: string | RegExp) => fireEvent.click(screen.getByRole("button", { name }));
beforeEach(() => {
  forgetKnown();
  vi.clearAllMocks();
});

it("has a word for everything the server can tell, and the same usual news", () => {
  const rust = readFileSync("../../crates/apps-control/src/notify.rs", "utf8");
  const list = (name: string) => [...new RegExp(`const ${name}: [^=]*= \\[([^\\]]*)\\]`).exec(rust)![1].replace(/\/\/.*/g, "").matchAll(/"([^"]+)"/g)].map((m) => m[1]).sort();
  expect([...all].sort()).toEqual(list("EVENTS"));
  expect([...usual].sort()).toEqual(list("DEFAULT_EVENTS"));
});

it("says whether a test arrived, and why it didn't", async () => {
  hears([target("ntf_1", "slack", "hooks.slack.com")]);
  render(<Section />);
  fireEvent.click(await screen.findByRole("button", { name: /^Slack/ }));
  vi.mocked(appsApi.testNotifyTarget).mockResolvedValueOnce({ ok: true, code: 200, error: null }).mockResolvedValueOnce({ ok: false, code: 404, error: "answered 404: no_service" });
  press("Send a test");
  expect(await screen.findByText("The test arrived")).toBeTruthy();
  press("Send a test");
  expect(await screen.findByText("The test didn't arrive. It answered 404")).toBeTruthy();
});

it("takes one address, knows whose it is, leads to its test, and shows what it signs with once", async () => {
  hears([]);
  render(<Section />);
  fireEvent.click(await screen.findByRole("button", { name: "Add a place" }));
  const type = (value: string) => fireEvent.input(screen.getByRole("textbox"), { target: { value } });
  type("https://example.com/hook");
  press("Add");
  expect(await screen.findByText("Slack's address starts with https://hooks.slack.com/")).toBeTruthy();
  type("https://discord.com/api/webhooks/1/a");
  vi.mocked(appsApi.addNotifyTarget).mockResolvedValueOnce(target("ntf_2", "discord", "discord.com"));
  press("Add");
  await waitFor(() => expect(appsApi.addNotifyTarget).toHaveBeenCalledWith("prj", { kind: "discord", url: "https://discord.com/api/webhooks/1/a" }));
  // It opens, and a test is the next press.
  await waitFor(() => expect(document.activeElement).toBe(screen.getByRole("button", { name: "Send a test" })));
  expect(screen.queryByRole("textbox")).toBeNull();
  vi.mocked(appsApi.addNotifyTarget).mockResolvedValueOnce(target("ntf_3", "webhook", "ci.acme.dev", { secret: "whsec_1" }));
  press("Add a place");
  fireEvent.click(screen.getByRole("button", { name: "Where to" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Your own address" }));
  type("https://ci.acme.dev/roll");
  press("Add");
  // Under its own name, before its test.
  const secret = await screen.findByText("whsec_1");
  expect(secret.closest(".ls-folded")?.querySelector("button")?.textContent).toMatch(/^ci\.acme\.dev/);
  expect(secret.compareDocumentPosition(screen.getByRole("button", { name: "Send a test" })) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  press("Done");
  expect(screen.queryByText("whsec_1")).toBeNull();
});

it("leaves whoever may not read the project's places with their own mail", async () => {
  hears(new ApiError("this API is for roll's admins for now", 403, "operator_only"), me({ targets: [target("ntf_1", "email", "the project's members", { to: "members" })] }));
  render(<Section />);
  expect(await screen.findByRole("radio", { name: "All of it" })).toBeTruthy();
  expect(screen.queryByText("Where they go")).toBeNull();
  vi.mocked(appsApi.setMyNotifications).mockResolvedValue(me({ none: true, targets: [target("ntf_1", "email", "", { to: "members" })] }));
  fireEvent.click(screen.getByRole("radio", { name: "None" }));
  await waitFor(() => expect(appsApi.setMyNotifications).toHaveBeenCalledWith("prj", { none: true }));
});
