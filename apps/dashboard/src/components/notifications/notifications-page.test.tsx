import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { forgetKnown } from "@/lib/known";
import { MY_PROBLEMS, notificationsApi, type NotificationsView, type NotifyPlace } from "@/lib/notifications-api";
import { NotificationsPage } from "./notifications-page";

const answers = vi.hoisted(() => ({ get: (_: string): unknown => undefined }));
vi.mock("@/lib/roll-api", async (orig) => ({ ...(await orig<typeof import("@/lib/roll-api")>()), call: async (_: string, path: string) => answers.get(path), callQuiet: async (path: string) => answers.get(path) }));
vi.mock("@/lib/accounts-session", async (orig) => ({ ...(await orig<typeof import("@/lib/accounts-session")>()), useSession: () => ({ status: "signed_in", user: { id: "usr_1" } }) }));
vi.mock("@/lib/notifications-api", async (orig) => {
  const real = await orig<typeof import("@/lib/notifications-api")>();
  return { ...real, notificationsApi: { ...real.notificationsApi, add: vi.fn(), change: vi.fn(), test: vi.fn(), myEmail: vi.fn() } };
});
vi.mock("@/components/link", () => ({ Link: ({ children, ...p }: React.ComponentProps<"a">) => <a {...p}>{children}</a> }));

const place = (id: string, kind: NotifyPlace["kind"], more: Partial<NotifyPlace> = {}): NotifyPlace => ({ id, kind, name: "", host: "", follows: "usual", created_at: 0, last: null, ...more });
const topics: NotificationsView["topics"] = [
  { id: "gateway.no_account", group: "Model gateway", name: "No account is left for a provider", severity: "critical", usual: true },
  { id: "gateway.signed_out", group: "Model gateway", name: "An account needs a new sign-in", severity: "warning", usual: true },
];
const problem = { id: "prb_1", topic: "gateway.signed_out", severity: "warning" as const, title: "A Claude account needs a new sign-in", text: "Its sign-in ended.", path: "/dashboard?model-access=acme", opened_at: Date.now(), closed_at: null };
function shows(more: Partial<NotificationsView>, role: string, mine: { id: string }[] = []) {
  const view: NotificationsView = { account: "org_1", places: [place("ntp_mail", "email", { to: "involved" })], problems: [], topics, mail: true, my_email: true, ...more };
  answers.get = (path) => (path.endsWith("/deliveries") ? [] : path === "/v1/orgs" ? [] : path === MY_PROBLEMS ? mine : path === "/v1/orgs/acme" ? { id: "org_1", name: "acme", display_name: "Acme", role } : view);
  render(<NotificationsPage owner={{ org: "acme" }} />);
}
const press = async (name: string | RegExp) => fireEvent.click(await screen.findByRole("button", { name }));
beforeEach(() => {
  forgetKnown();
  vi.clearAllMocks();
});

it("shows what's wrong, with the way to it for who can end it, and a member only their own email to change", async () => {
  shows({ problems: [problem, { ...problem, id: "prb_2", title: "Somebody else's" }], places: [place("ntp_mail", "email", { to: "involved" }), place("ntp_ops", "slack", { name: "#ops", last: { id: "ntd_1", topic: "gateway.signed_out", title: problem.title, over: false, status: "failed", attempts: 1, code: 404, error: "answered 404", at: 0 } })] }, "member", [problem]);
  expect(await screen.findByText(problem.title)).toBeTruthy();
  // Not on the other one: getByRole wants exactly one.
  expect((await screen.findByRole("link", { name: "Fix it" })).getAttribute("href")).toBe(problem.path);
  expect(screen.queryByRole("button", { name: "Add a place" })).toBeNull();
  // One that stopped working says so without being opened.
  expect(screen.getByRole("button", { name: /^Slack, #ops/ }).textContent).toContain("The last message didn't arrive");
  vi.mocked(notificationsApi.myEmail).mockResolvedValueOnce({ my_email: false });
  fireEvent.click(screen.getByRole("switch", { name: /Email to you/ }));
  await waitFor(() => expect(notificationsApi.myEmail).toHaveBeenCalledWith({ org: "acme" }, false));
});

it("adds a place by its address alone, and leads to a test", async () => {
  shows({}, "owner");
  await press("Add a place");
  fireEvent.input(screen.getByRole("textbox", { name: "Slack's address" }), { target: { value: "https://discord.com/api/webhooks/1/a" } });
  fireEvent.input(screen.getByRole("textbox", { name: /^Name/ }), { target: { value: "#ops" } });
  vi.mocked(notificationsApi.add).mockResolvedValueOnce(place("ntp_2", "discord", { name: "#ops", host: "discord.com" }));
  await press("Add");
  await waitFor(() => expect(notificationsApi.add).toHaveBeenCalledWith({ org: "acme" }, { kind: "discord", name: "#ops", url: "https://discord.com/api/webhooks/1/a" }));
  vi.mocked(notificationsApi.test).mockResolvedValueOnce({ ok: false, code: 404, error: "answered 404" });
  await press("Send a test");
  expect(await screen.findByText("The test didn't arrive. It answered 404")).toBeTruthy();
});
