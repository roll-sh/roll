import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";

const session = vi.hoisted(() => ({ status: "mfa_required" as string, methods: ["totp"] }));
const acc = vi.hoisted(() => ({ info: vi.fn(), emailStart: vi.fn(), emailVerify: vi.fn(), signOut: vi.fn() }));
vi.mock("@tanstack/react-router", async (orig) => ({ ...(await orig<typeof import("@tanstack/react-router")>()), useNavigate: () => vi.fn() }));
vi.mock("@/components/link", () => ({ Link: ({ href, children, ...rest }: { href: string; children: React.ReactNode }) => <a href={href} {...rest}>{children}</a> }));
vi.mock("@/lib/accounts-api", async (orig) => {
  const real = await orig<typeof import("@/lib/accounts-api")>();
  return { ...real, accountsApi: { ...real.accountsApi, info: acc.info, emailStart: acc.emailStart, emailVerify: acc.emailVerify }, signOut: acc.signOut, useSession: () => session, refreshSession: vi.fn() };
});
const { AccountsError } = await import("@/lib/accounts-api");
const { SignInPage } = await import("./signin");
const { MarkStateProvider } = await import("./mark-state");

/** Sign-in is never a dead end: roll out of reach says so and tries again (never "not set up"), and
 *  a second factor someone can't give leaves them a way back to the start. */
it("tries again when roll can't be reached, and leaves the second-factor step for another way", async () => {
  acc.info.mockRejectedValueOnce(new TypeError("Failed to fetch")).mockResolvedValue({ providers: { email: true, github: true, google: false } });
  acc.signOut.mockImplementation(async () => void (session.status = "anonymous"));
  session.status = "anonymous";
  const { unmount } = render(<MarkStateProvider><SignInPage /></MarkStateProvider>);
  expect(await screen.findByText(/Can't reach roll right now/)).toBeTruthy();
  expect(screen.queryByText(/isn't set up/)).toBeNull();
  await userEvent.click(screen.getByRole("button", { name: "Try again" }));
  expect(await screen.findByRole("button", { name: /Continue with GitHub/ })).toBeTruthy();
  unmount();

  session.status = "mfa_required";
  render(<MarkStateProvider><SignInPage step="second_factor" /></MarkStateProvider>);
  expect(await screen.findByText("One more step")).toBeTruthy();
  await userEvent.click(screen.getByRole("button", { name: "Sign in another way" }));
  await waitFor(() => expect(acc.signOut).toHaveBeenCalled());
  expect(await screen.findByText("Sign in to roll")).toBeTruthy();
});

/** Someone new while roll is in beta proved their address: they read that they're on the list, not
 *  that something failed, whichever way they came (a code here; GitHub and Google by `?error=`). */
it("puts someone new on the beta's list", async () => {
  session.status = "anonymous";
  acc.info.mockResolvedValue({ providers: { email: true, github: true, google: false }, beta: true });
  acc.emailStart.mockResolvedValue({ challenge: "chl_1" });
  acc.emailVerify.mockRejectedValue(new AccountsError("on the list", 403, "beta_requested"));
  const { unmount } = render(<MarkStateProvider><SignInPage /></MarkStateProvider>);
  expect(await screen.findByText(/New here\?/)).toBeTruthy();
  await userEvent.type(screen.getByPlaceholderText("you@company.com"), "eve@example.org{Enter}");
  await userEvent.type(await screen.findByPlaceholderText("000000"), "123456");
  expect(await screen.findByText("You're on the list")).toBeTruthy();
  expect(screen.queryByRole("alert")).toBeNull();
  unmount();

  render(<MarkStateProvider><SignInPage error="beta_requested" /></MarkStateProvider>);
  expect(await screen.findByText("You're on the list")).toBeTruthy();
  expect(screen.queryByRole("alert")).toBeNull();
});
