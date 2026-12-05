import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { Batch, Environment, Secret } from "@/lib/secrets-api";
import { BulkBar } from "./bulk";

const api = { secrets: vi.fn(async () => [{ key: "STRIPE_KEY", type: "shared", source: { kind: "own" } }]), batch: vi.fn() };
vi.mock("./secrets-page", () => ({ useSecrets: () => ({ api, standard: [], go: vi.fn() }) }));

const secret = (key: string) => ({ key, type: "shared", version: 3, tags: [], source: { kind: "own" } }) as unknown as Secret;

it("moving onto a folder that has one of the keys asks first (Enter or Move), keeping the selection, and replaces only once its button is pressed", async () => {
  const onWrite = vi.fn(async (_run: unknown, _batch: Batch) => true);
  const onDone = vi.fn();
  render(<BulkBar env={{ slug: "staging" } as Environment} path="/" picked={[secret("STRIPE_KEY"), secret("API_URL")]} onWrite={onWrite} onDone={onDone} onClear={vi.fn()} onNote={vi.fn()} />);
  fireEvent.click(screen.getByRole("button", { name: "Move" }));
  const folder = screen.getByRole("textbox", { name: "Move to folder" });
  fireEvent.change(folder, { target: { value: "/api" } });
  // Enter does what Move does; on the question it waits for the button.
  fireEvent.keyDown(folder, { key: "Enter" });

  expect(await screen.findByText("STRIPE_KEY exists in /api.")).toBeTruthy();
  expect(onWrite).not.toHaveBeenCalled();
  expect(onDone).not.toHaveBeenCalled();
  fireEvent.keyDown(folder, { key: "Enter" });
  expect(onWrite).not.toHaveBeenCalled();

  fireEvent.click(screen.getByRole("button", { name: "Replace and move" }));
  await waitFor(() => expect(onWrite).toHaveBeenCalledTimes(1));
  expect(onWrite.mock.calls[0][1].ops).toEqual([
    { op: "move", key: "STRIPE_KEY", path: "/", to: "/api", if_version: 3, replace: true },
    { op: "move", key: "API_URL", path: "/", to: "/api", if_version: 3, replace: true },
  ]);
  expect(onDone).toHaveBeenCalled();
});
