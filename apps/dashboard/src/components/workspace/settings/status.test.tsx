import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { appsApi, type Environment, type Service, type StatusPage } from "@/lib/apps-api";
import { forgetKnown } from "@/lib/known";
import type { WorkspaceProject } from "@/lib/workspace-api";
import type { Address } from "../../resource/address";
import { useKept } from "../../resource/settings";
import { wrongTime } from "./incidents";
import { hostIn } from "./own-domain";
import { readChecked, Status } from "./status";

const answers = vi.hoisted(() => ({ page: null as unknown }));
vi.mock("@/lib/apps-api", async (orig) => {
  const real = await orig<typeof import("@/lib/apps-api")>();
  const none = async () => {
    throw Object.assign(new Error("none"), { status: 404 });
  };
  const statusPage = async () => answers.page ?? none();
  return { ...real, appsApi: { ...real.appsApi, statusPage: vi.fn(statusPage), putStatusPage: vi.fn(), deleteStatusPage: vi.fn(), environment: vi.fn(), incidents: async () => [], statusDomain: none } };
});

const page = (more: Partial<StatusPage> = {}): StatusPage => ({ title: "shop status", url: "https://status-k3v9.roll.app", items: [{ service: "svc", check: "Home" }], ...more });
function Section({ services = [] }: { services?: Service[] }) {
  return <Status project={{ id: "prj", name: "shop" } as WorkspaceProject} may kept={useKept()} address={{} as Address} services={services} />;
}
const press = (name: string) => fireEvent.click(screen.getByRole("button", { name }));
beforeEach(() => {
  forgetKnown();
  vi.clearAllMocks();
  answers.page = null;
});

it("changes one thing of the page and keeps the rest as it is by now", async () => {
  answers.page = page();
  render(<Section />);
  const title = await screen.findByRole("textbox", { name: "Its title" });
  // Somebody else took it off meanwhile. What isn't sent would be reset.
  answers.page = page({ items: [{ service: "svc", check: "Checkout" }] });
  fireEvent.focus(title);
  fireEvent.change(title, { target: { value: "Is shop up?" } });
  vi.mocked(appsApi.putStatusPage).mockResolvedValueOnce(page({ title: "Is shop up?" }));
  fireEvent.blur(title);
  await waitFor(() => expect(appsApi.putStatusPage).toHaveBeenCalledWith("prj", { title: "Is shop up?", items: [{ service: "svc", check: "Checkout" }] }));
});

it("says what goes with the page before it's taken down", async () => {
  answers.page = page();
  render(<Section />);
  fireEvent.click(await screen.findByRole("button", { name: "Take it down" }));
  expect(appsApi.deleteStatusPage).not.toHaveBeenCalled();
  expect(screen.getByText("The incidents on it. A page made again gets another address.")).toBeTruthy();
  press("Take it down");
  await waitFor(() => expect(appsApi.deleteStatusPage).toHaveBeenCalledWith("prj"));
  expect(await screen.findByRole("button", { name: "Make it…" })).toBeTruthy();
});

it("shows every name anybody will be able to read before the page is made", async () => {
  const web = { id: "svc", name: "web", environments: [{ name: "production" }] } as unknown as Service;
  vi.mocked(appsApi.environment).mockResolvedValue({ checks: [{ name: "Home" }, { name: "Internal admin" }], heartbeats: [] } as unknown as Environment);
  vi.mocked(appsApi.putStatusPage).mockResolvedValueOnce(page());
  render(<Section services={[web]} />);
  fireEvent.click(await screen.findByRole("button", { name: "Make it…" }));
  expect(await screen.findByText(/web · Home and web · Internal admin/)).toBeTruthy();
  expect(appsApi.putStatusPage).not.toHaveBeenCalled();
  press("Make it");
  await waitFor(() => expect(appsApi.putStatusPage).toHaveBeenCalled());
});

it("offers what's checked in every environment but a preview", async () => {
  const web = { id: "svc", name: "web", environments: [{ name: "production" }, { name: "staging" }, { name: "pr-1", ephemeral: true }] } as unknown as Service;
  const asked: string[] = [];
  const all = await readChecked([web], async (_, env) => (asked.push(env), { checks: [{ name: "Home" }], heartbeats: env === "production" ? [{ name: "Export" }] : [] } as unknown as Environment));
  expect(asked).toEqual(["production", "staging"]);
  expect(all.map((a) => a.name)).toEqual(["web · Home", "web · Export", "web (staging) · Home"]);
});

it("plans no maintenance the server would refuse", () => {
  const [now, hour] = [Date.UTC(2026, 11, 24), 3_600_000];
  expect(wrongTime(now + hour, now + 2 * hour, now)).toBeUndefined();
  expect(wrongTime(now - hour, now + hour, now)).toBe("It begins in the past");
  expect(wrongTime(now + 2 * hour, now + hour, now)).toBe("It ends before it begins");
  expect(wrongTime(now + hour, now + 8 * 24 * hour + hour, now)).toBe("It can take a week at most");
  expect(wrongTime(NaN, NaN, now)).toBe("It begins in the past");
});

it("takes a domain as it was pasted", () => {
  expect(hostIn(" https://Status.Example.com/incidents?x=1 ")).toBe("status.example.com");
  expect(hostIn("*.preview.example.com.")).toBe("*.preview.example.com");
});
