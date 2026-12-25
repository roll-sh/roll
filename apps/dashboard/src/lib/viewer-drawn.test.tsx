import { act } from "@testing-library/react";
import { hydrateRoot } from "react-dom/client";
import { afterEach, expect, it, vi } from "vitest";
import { useViewer } from "./viewer";

vi.mock("./accounts-session", async (real) => ({ ...(await real<typeof import("./accounts-session")>()), useSession: () => ({ status: "loading" }) }));

function Who() {
  return useViewer().status === "checking" ? <p>numbers</p> : <i>nobody</i>;
}

afterEach(() => {
  document.documentElement.removeAttribute("data-signed-in");
  document.body.innerHTML = "";
});

it("draws a page first as the server did, though the cookie went meanwhile", async () => {
  document.documentElement.setAttribute("data-signed-in", "");
  document.body.innerHTML = "<div><p>numbers</p></div>";
  const box = document.body.firstElementChild!;
  const again = vi.fn();
  await act(async () => void hydrateRoot(box, <Who />, { onRecoverableError: again }));
  expect(again).not.toHaveBeenCalled();
  expect(box.textContent).toBe("nobody");
});
