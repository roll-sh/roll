import { act, fireEvent, render, screen } from "@testing-library/react";
import { useEffect, useState } from "react";
import { flushSync } from "react-dom";
import { describe, expect, it, vi } from "vitest";
import type { Environment } from "@/lib/secrets-api";
import { Inspector } from "../workspace/inspector";
import { type Drawer, HistoryDrawer } from "./history";

const api = { changes: vi.fn(async () => []) };
vi.mock("./secrets-page", () => ({ useSecrets: () => ({ api, project: { id: "prj_1", name: "shop" } }) }));

const env = { slug: "production", name: "Production" } as Environment;

/**
 * History as the canvas's secrets panel has it: inside the inspector's sheet, beside a list whose
 * own Escape re-renders the page (it clears the selected rows) before History's listener runs.
 */
function Canvas({ onPanelClose }: { onPanelClose: () => void }) {
  const [drawer, setDrawer] = useState<Drawer | null>(null);
  const [, setSelected] = useState(0);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && flushSync(() => setSelected((n) => n + 1));
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);
  return (
    <Inspector open wide onClose={onPanelClose}>
      <button onClick={() => setDrawer({ kind: "changes" })}>History</button>
      <HistoryDrawer env={env} drawer={drawer} onClose={() => setDrawer(null)} onDrawer={setDrawer} onChanged={() => {}} />
    </Inspector>
  );
}

describe("the History drawer", () => {
  it("closes on Escape, and the canvas's panel around it stays open until the next one", async () => {
    const onPanelClose = vi.fn();
    render(<Canvas onPanelClose={onPanelClose} />);
    // Opened after the page's own listeners, as it is: the drawer mounts when it's first opened.
    const button = screen.getByRole("button", { name: "History" });
    fireEvent.click(button);
    await act(async () => {});
    const history = screen.getByRole("complementary", { name: "History" });
    expect(history.getAttribute("aria-hidden")).toBe("false");

    button.focus();
    fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
    expect(history.getAttribute("aria-hidden")).toBe("true");
    expect(onPanelClose).not.toHaveBeenCalled();

    fireEvent.keyDown(button, { key: "Escape" });
    expect(onPanelClose).toHaveBeenCalledOnce();
  });
});
