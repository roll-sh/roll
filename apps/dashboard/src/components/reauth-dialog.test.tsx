import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeAll, expect, it, vi } from "vitest";
import { accountsApi } from "@/lib/accounts-api";
import { toDo, withReauth } from "@/lib/reauth";
import { ReauthDialog } from "./reauth-dialog";

// The box loads when it's first asked for, which on a busy machine takes longer than a test waits for it.
beforeAll(async () => void (await import("./reauth-box")), 60_000);

it("a change that needs a fresh proof asks for it, runs again once confirmed, and stands refused when closed", async () => {
  vi.spyOn(accountsApi, "reauthInfo").mockResolvedValue({ fresh_until: 0, methods: ["totp"] });
  const reauth = vi.spyOn(accountsApi, "reauth").mockResolvedValue({ fresh_until: 1 });
  render(<ReauthDialog />);
  const refused = Object.assign(new Error("reauth"), { code: "reauth_required" });

  const change = vi.fn().mockRejectedValueOnce(refused).mockResolvedValueOnce("changed");
  let result: Promise<unknown> = Promise.resolve();
  act(() => void (result = withReauth(change)));
  const field = await screen.findByLabelText(/Code from your authenticator app/);
  fireEvent.change(field, { target: { value: "123456" } });
  await expect(result).resolves.toBe("changed");
  expect(reauth).toHaveBeenCalledExactlyOnceWith({ code: "123456" });
  expect(change).toHaveBeenCalledTimes(2);
  // The box shows it worked, then goes by itself.
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull(), { timeout: 3000 });

  const again = vi.fn().mockRejectedValue(refused);
  let second: Promise<unknown> = Promise.resolve();
  act(() => void (second = withReauth(again).catch((e: Error) => e.message)));
  fireEvent.click(await screen.findByRole("button", { name: "Close" }));
  await expect(second).resolves.toBe("Not confirmed: nothing changed.");
  expect(again).toHaveBeenCalledTimes(1);
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});

it("someone who signs in with GitHub confirms there, and the change goes on by itself", async () => {
  const w = { location: { href: "" }, close: vi.fn(), opener: window };
  vi.spyOn(window, "open").mockReturnValue(w as unknown as Window);
  const info = vi.spyOn(accountsApi, "reauthInfo").mockResolvedValue({ fresh_until: 10, methods: ["github"] });
  const start = vi.spyOn(accountsApi, "oauthStart").mockResolvedValue({ url: "https://github.test/authorize" });
  render(<ReauthDialog />);
  const change = vi.fn().mockRejectedValueOnce(Object.assign(new Error("reauth"), { code: "reauth_required" })).mockResolvedValueOnce("changed");
  let result: Promise<unknown> = Promise.resolve();
  act(() => void (result = toDo("Open deploys again", () => toDo("Change an environment", () => withReauth(change)))));
  // It says what was pressed, in the words of whoever knows whose it is.
  await screen.findByText(/To open deploys again, roll checks first/);
  fireEvent.click(await screen.findByRole("button", { name: /Continue with GitHub/ }));
  await screen.findByText(/Finish with GitHub/);
  expect(start).toHaveBeenCalledWith("github", { intent: "confirm" });
  expect(w.location.href).toBe("https://github.test/authorize");
  // Not done yet: nothing runs. Then roll has the proof.
  expect(change).toHaveBeenCalledTimes(1);
  info.mockResolvedValue({ fresh_until: 20, methods: ["github"] });
  await expect(result).resolves.toBe("changed");
  expect(w.close).toHaveBeenCalled();
});
