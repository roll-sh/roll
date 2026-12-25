import { act, render, screen } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { acknowledgeEnded, clearSession, setSession } from "@/lib/storage-session";
import { ForIamUser, SIGNIN_HREF } from "./console";

const navigate = vi.hoisted(() => vi.fn());
vi.mock("@tanstack/react-router", async (orig) => ({ ...(await orig<typeof import("@tanstack/react-router")>()), useNavigate: () => navigate }));
vi.mock("../app-shell", () => ({ AppShell: () => null }));

const session = (ms: number) => ({ token: "t", expires_at: Date.now() + ms, account_id: "123456789012", account_alias: null, user: "iris", arn: "", mfa: false });
const page = (to?: string) => <ForIamUser to={to}>old page</ForIamUser>;
const led = () => navigate.mock.calls.map(([to]) => to);

beforeEach(() => {
  clearSession();
  acknowledgeEnded();
  navigate.mockClear();
});

it("keeps the old storage pages for an IAM user, and leads everybody else on", () => {
  const { rerender, unmount } = render(page());
  expect(led()).toEqual([]);
  rerender(page("/dashboard"));
  expect(screen.queryByText("old page")).toBeNull();
  expect(led()).toEqual([{ href: "/dashboard", replace: true }]);
  unmount();
  navigate.mockClear();

  act(() => setSession(session(60_000)));
  render(page("/dashboard"));
  expect(screen.getByText("old page")).toBeInTheDocument();
  expect(led()).toEqual([]);
  // Signed out, or ended by the server: to their own sign-in, never to roll's pages.
  act(() => clearSession(true));
  expect(led()).toEqual([{ href: SIGNIN_HREF, replace: true }]);
});

it("sends an IAM user whose session ran out while they were away to their sign-in", () => {
  act(() => setSession(session(-1)));
  render(page("/dashboard"));
  expect(led().at(-1)).toEqual({ href: SIGNIN_HREF, replace: true });
  expect(led()).not.toContainEqual({ href: "/dashboard", replace: true });
});
