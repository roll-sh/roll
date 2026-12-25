import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { storageApi } from "@/lib/storage-api";
import type { Known } from "../data";
import type { Kept } from "./change";

const confirmAction = vi.hoisted(() => vi.fn<(message: string) => Promise<boolean>>());
vi.mock("@/components/confirm-dialog", () => ({ confirmAction }));
const bucket = { name: "assets", branches: ["pr-1", "pr-2"], signed_until: null } as unknown as Known;
const can = { manage: true, contents: true, change: true };
vi.mock("../data", async (orig) => ({ ...(await orig<typeof import("../data")>()), useHere: () => ({ main: bucket, bucket, again: async () => {} }) }));
vi.mock("../../open", async (orig) => ({ ...(await orig<typeof import("../../open")>()), useOpenCard: () => ({ can }) }));

const { Signed } = await import("./reading");
const kept = { kept: null, keep: vi.fn(), save: (run: () => Promise<unknown>) => run(), done: vi.fn() } as unknown as Kept;

it("ends signed addresses only after a yes, and only where the server and the role can", async () => {
  const ended = vi.spyOn(storageApi, "endSigned").mockResolvedValue({ signed_until: 1000 });
  const { rerender, container } = render(<Signed kept={kept} />);
  const press = () => fireEvent.click(screen.getByRole("button", { name: "End them all" }));
  confirmAction.mockResolvedValueOnce(false);
  press();
  await waitFor(() => expect(confirmAction).toHaveBeenCalledOnce());
  expect(confirmAction.mock.calls[0][0]).toMatch(/^End all signed addresses of assets\? Shared links stop working at once.*can't be undone.*Its 2 branches' addresses keep working\.$/);
  expect(ended).not.toHaveBeenCalled();
  confirmAction.mockResolvedValueOnce(true);
  press();
  await waitFor(() => expect(ended).toHaveBeenCalledWith("assets"));

  can.manage = false;
  rerender(<Signed kept={{ ...kept }} />);
  expect(container).toBeEmptyDOMElement();
  can.manage = true;
  bucket.signed_until = undefined;
  rerender(<Signed kept={{ ...kept }} />);
  expect(container).toBeEmptyDOMElement();
});
