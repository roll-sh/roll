import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { CLIPBOARD_MS } from "@/lib/clipboard";
import type { Environment } from "@/lib/secrets-api";
import { EsoDialog } from "./eso-dialog";

const api = { createToken: vi.fn(async () => ({ token: "rlt_fake_eso_token" })) };
vi.mock("./secrets-page", () => ({ useSecrets: () => ({ api, project: { id: "prj_1", name: "shop" } }) }));

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("the Kubernetes dialog", () => {
  it("clears its manifests, which hold a new read token, from the clipboard like any value", async () => {
    let board = "";
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: async (t: string) => void (board = t) } });
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    render(<EsoDialog open onClose={() => {}} env={{ slug: "production", name: "Production" } as Environment} path="/" />);
    fireEvent.click(screen.getByRole("button", { name: "Create token and show manifests" }));
    const copy = await screen.findByRole("button", { name: "Copy" });
    vi.useFakeTimers();
    fireEvent.click(copy);
    await vi.advanceTimersByTimeAsync(0);
    expect(board).toContain("rlt_fake_eso_token");
    await vi.advanceTimersByTimeAsync(CLIPBOARD_MS);
    expect(board).toBe("");
  });
});
