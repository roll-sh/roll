import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import type { User } from "@/lib/accounts-api";

const acc = vi.hoisted(() => ({ info: vi.fn(), invite: vi.fn(), oauthStart: vi.fn() }));
vi.mock("@/lib/accounts-api", async (orig) => {
  const real = await orig<typeof import("@/lib/accounts-api")>();
  return { ...real, accountsApi: { ...real.accountsApi, ...acc } };
});
vi.mock("./agents/use-connection", () => ({ useShownOwner: () => ({ owner: "meszmate", admin: true }) }));
const { SignInAsYourself } = await import("./sign-in-yourself");

/** The operator's token becomes the person who holds its owner: an admin invite claiming the owner
 *  it works as, then GitHub at that address (docs/accounts.md, "Claiming an owner"). */
it("makes the invite that claims the owner in use, then signs in with GitHub", async () => {
  acc.info.mockResolvedValue({ providers: { email: false, github: true, google: false } });
  acc.invite.mockResolvedValue({ token: "rli_x", url: "https://roll.test/signin?invite=rli_x", claims: true });
  acc.oauthStart.mockResolvedValue({ url: "https://github.test/authorize" });
  const token = await import("@/lib/code-token");
  token.setToken("operator-token", true);
  render(<SignInAsYourself users={[]} />);
  expect(screen.getByRole("textbox", { name: "Handle" })).toHaveValue("meszmate");
  await userEvent.type(screen.getByRole("textbox", { name: "Your email" }), "me@example.com");
  await userEvent.click(await screen.findByRole("button", { name: "Continue with GitHub" }));
  await waitFor(() => expect(acc.oauthStart).toHaveBeenCalledWith("github", { invite: "rli_x", return_to: "/dashboard" }));
  expect(acc.invite).toHaveBeenCalledWith("me@example.com", { admin: true, handle: "meszmate" });
  // On to GitHub as the person: this browser no longer acts with the operator's token.
  await waitFor(() => expect(token.getToken()).toBeUndefined());
});

it("sends the operator to sign in when an account already holds the owner", () => {
  acc.info.mockResolvedValue({ providers: { email: true, github: true, google: false } });
  render(<SignInAsYourself users={[{ handle: "meszmate", email: "me@example.com" } as User]} />);
  expect(screen.queryByRole("textbox", { name: "Your email" })).toBeNull();
  expect(screen.getByRole("link", { name: "Sign in with that address" })).toHaveAttribute("href", "/signin");
});
