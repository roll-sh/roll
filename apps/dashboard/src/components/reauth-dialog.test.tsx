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
