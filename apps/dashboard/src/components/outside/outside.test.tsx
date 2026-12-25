import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { sealShare } from "@/lib/secrets-share";
import { RequestPage } from "./request";
import { SharePage } from "./share";

afterEach(() => (cleanup(), vi.unstubAllGlobals(), history.replaceState(null, "", "/")));

const answers = (status: number, body?: unknown) => {
  const asked = vi.fn((_url: string, _init?: RequestInit) => Promise.resolve(new Response(body === undefined ? null : JSON.stringify(body), { status })));
  vi.stubGlobal("fetch", asked);
  return asked;
};
const peek = { note: "", views_left: 1, expires_at: Date.now() + 36e5 };

it("opens a share once with the link's key, and never without it", async () => {
  const { ciphertext, key } = sealShare("example-value");
  const asked = answers(200, { ciphertext });
  history.replaceState(null, "", "/share/one#" + key.slice(0, 20));
  render(<SharePage id="one" peek={peek} now={Date.now()} />);
  expect(screen.getByRole("alert").textContent).toContain("It wasn't used up");
  expect(screen.queryByRole("button")).toBeNull();
  expect(asked).not.toHaveBeenCalled();
  cleanup();

  history.replaceState(null, "", "/share/one#" + key);
  render(<SharePage id="one" peek={peek} now={Date.now()} />);
  await userEvent.click(await screen.findByRole("button", { name: "Open it" }));
  expect((await screen.findByLabelText("The secret")).textContent).toBe("example-value");
  expect(location.hash).toBe("");
  expect(asked).toHaveBeenCalledTimes(1);
});

it("sends an asked for value sealed, and keeps nothing of it", async () => {
  const asked = answers(204);
  // X25519's base point: any valid key does.
  const nine = btoa(String.fromCharCode(9, ...Array(31).fill(0))).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "");
  render(<RequestPage token="rlq_x" peek={{ id: "vrq_1", note: "", keys: ["KLARNA_PASSWORD"], expires_at: Date.now() + 36e5, public_key: nine, asked_by: "iris", project: "shop" }} now={Date.now()} />);
  await userEvent.type(screen.getByLabelText("KLARNA_PASSWORD"), "example-value");
  await userEvent.click(screen.getByRole("button", { name: "Send to iris" }));
  await waitFor(() => expect(screen.getByRole("heading").textContent).toBe("iris has it"));
  expect(String(asked.mock.calls[0][1]?.body)).not.toContain("example-value");
  expect(document.body.innerHTML).not.toContain("example-value");
});
