import { act, fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { TotpCheck } from "./totp-check";

/** A code from an authenticator app is checked against the seed: yes or no, and the code cleared. */
it("checks a code against a TOTP seed and says whether it matches", async () => {
  const check = vi.fn().mockResolvedValueOnce({ valid: false }).mockResolvedValueOnce({ valid: true });
  render(<TotpCheck name="GITHUB_2FA" check={check} />);
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Check a code against GITHUB_2FA" })));
  const box = screen.getByRole("textbox", { name: "A code for GITHUB_2FA" });
  fireEvent.change(box, { target: { value: "123 456" } });
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Check" })));
  expect(check).toHaveBeenCalledWith("123456");
  expect(screen.getByRole("status")).toHaveTextContent("It doesn't match");
  expect(box).toHaveValue("");
  fireEvent.change(box, { target: { value: "654321" } });
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Check" })));
  expect(screen.getByRole("status")).toHaveTextContent("It matches");
});
