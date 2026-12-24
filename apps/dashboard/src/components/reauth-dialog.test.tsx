import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { accountsApi } from "@/lib/accounts-api";
import { withReauth } from "@/lib/reauth";
import { ReauthDialog } from "./reauth-dialog";

it("a change that needs a fresh proof asks for it, runs again once confirmed, and stands refused on Cancel", async () => {
  vi.spyOn(accountsApi, "reauthInfo").mockResolvedValue({ fresh_until: 0, methods: ["totp"] });
  const reauth = vi.spyOn(accountsApi, "reauth").mockResolvedValue({ fresh_until: 1 });
  render(<ReauthDialog />);
  const refused = Object.assign(new Error("reauth"), { code: "reauth_required" });

  const change = vi.fn().mockRejectedValueOnce(refused).mockResolvedValueOnce("changed");
  let result: Promise<unknown> = Promise.resolve();
  act(() => void (result = withReauth(change)));
  const field = await screen.findByLabelText(/Code from your authenticator app/);
  fireEvent.change(field, { target: { value: "123456" } });
  fireEvent.click(screen.getByRole("button", { name: "Confirm" }));
  await expect(result).resolves.toBe("changed");
  expect(reauth).toHaveBeenCalledWith({ code: "123456" });
  expect(change).toHaveBeenCalledTimes(2);

  const again = vi.fn().mockRejectedValue(refused);
  let second: Promise<unknown> = Promise.resolve();
  act(() => void (second = withReauth(again).catch((e: Error) => e.message)));
  fireEvent.click(await screen.findByRole("button", { name: "Cancel" }));
  await expect(second).resolves.toBe("Not confirmed: nothing changed.");
  expect(again).toHaveBeenCalledTimes(1);
  await waitFor(() => expect(screen.queryByText("Confirm it's you")).toBeNull());
});

it("somebody with only GitHub confirms by signing in with it again, and only as themselves", async () => {
  vi.spyOn(accountsApi, "reauthInfo").mockResolvedValueOnce({ fresh_until: 0, methods: [] }).mockResolvedValue({ fresh_until: Date.now() + 60_000, methods: [] });
  const me = vi.spyOn(accountsApi, "me").mockResolvedValue({ id: "usr_maya", identities: [{ provider: "github", login: "maya", email: "maya@acme.test" }] } as never);
  const start = vi.spyOn(accountsApi, "oauthStart").mockResolvedValue({ url: "https://github.test/authorize" });
  const popup = { location: { href: "" }, close: vi.fn() };
  vi.spyOn(window, "open").mockReturnValue(popup as never);
  vi.stubGlobal("fetch", vi.fn(async () => new Response(JSON.stringify({ status: "anonymous" }))));
  render(<ReauthDialog />);
  const refused = Object.assign(new Error("reauth"), { code: "reauth_required" });

  const change = vi.fn().mockRejectedValueOnce(refused).mockResolvedValueOnce("made");
  let result: Promise<unknown> = Promise.resolve();
  act(() => void (result = withReauth(change)));
  fireEvent.click(await screen.findByRole("button", { name: "Confirm with GitHub" }));
  await expect(result).resolves.toBe("made");
  expect(start).toHaveBeenCalledWith("github", { return_to: "/signin?step=confirmed" });
  expect(popup.location.href).toBe("https://github.test/authorize");
  expect(popup.close).toHaveBeenCalled();

  const theirs = vi.fn().mockRejectedValue(refused);
  act(() => void withReauth(theirs).catch(() => {}));
  const button = await screen.findByRole("button", { name: "Confirm with GitHub" });
  me.mockResolvedValue({ id: "usr_sam", identities: [] } as never);
  fireEvent.click(button);
  await screen.findByText(/signed in somebody else/, undefined, { timeout: 4000 });
  expect(theirs).toHaveBeenCalledTimes(1);
});
