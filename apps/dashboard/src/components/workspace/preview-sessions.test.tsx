import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { codeApi } from "@/lib/code-api";
import { previewsApi, sessionRecording, type Preview, type SessionRecording } from "@/lib/previews-api";
import { Sessions } from "./preview-sessions";

vi.mock("@/lib/previews-api", async (orig) => {
  const real = await orig<typeof import("@/lib/previews-api")>();
  return { ...real, sessionRecording: vi.fn(), previewsApi: { ...real.previewsApi, sessions: vi.fn(), attachSession: vi.fn() } };
});

vi.mock("@/lib/code-api", async (orig) => {
  const real = await orig<typeof import("@/lib/code-api")>();
  return { ...real, codeApi: { ...real.codeApi, submitReview: vi.fn() } };
});

const ORIGIN = "https://web-pr7-shop.preview.roll.site";
const SESSION = `pvs_${"a".repeat(24)}`;
const preview = { id: "pv_1", change: "chg_1", project: "prj_1", slug: "pr7-shop", title: "", url: `${ORIGIN}/`, updated_at: 1 } as Preview;

// jsdom leaves a `srcdoc` frame on about:blank: stand in for the browser, which loads it.
document.addEventListener(
  "load",
  (e) => {
    const doc = e.target instanceof HTMLIFrameElement ? e.target.contentDocument : null;
    const srcdoc = e.target instanceof HTMLIFrameElement ? e.target.getAttribute("srcdoc") : null;
    if (!doc || !srcdoc || doc.head.firstChild) return;
    doc.open();
    doc.write(srcdoc);
    doc.close();
  },
  true,
);

const kept: SessionRecording = {
  session: SESSION,
  origin: ORIGIN,
  recording: {
    v: 1,
    path: "/checkout",
    at: 6000,
    events: [
      { k: "snap", t: 1000, w: 1280, h: 800, x: 0, y: 0, nodes: [{ i: 1, p: 0, n: "html" }, { i: 2, p: 1, n: "body" }, { i: 3, p: 2, n: "h1" }, { i: 4, p: 3, x: "Pay now" }] },
      { k: "mut", t: 2000, text: [[4, "Payment failed"]] },
    ],
  },
};

/** The team's kept sessions on the sheet: each says who, where and what went wrong; one opens in
 * the player, and a note left on the moment shown posts as a page's note does and carries the
 * session's replay up to that moment. */
it("lists the kept sessions, plays one, and notes the moment shown with its replay", async () => {
  vi.mocked(previewsApi.sessions).mockResolvedValue({
    on: true,
    days: 3,
    sessions: [
      { id: SESSION, by: "ada", service: "web", path: "/checkout", why: ["error", "request"], ms: 5000, size: 900, at: Date.now() - 60_000 },
      { id: `pvs_${"b".repeat(24)}`, by: "bob", service: "web", path: "/", why: [], ms: 48_000, size: 700, at: Date.now() - 120_000 },
    ],
  });
  vi.mocked(sessionRecording).mockResolvedValue(kept);
  vi.mocked(codeApi.submitReview).mockResolvedValue({ id: "rev_9" } as Awaited<ReturnType<typeof codeApi.submitReview>>);
  vi.mocked(previewsApi.attachSession).mockResolvedValue({ note: "rev_9", recording: true });
  render(<Sessions preview={preview} />);

  const row = await screen.findByRole("button", { name: /ada.*\/checkout.*error, failed request/ });
  expect(screen.getByRole("button", { name: /bob.*sample/ })).toBeInTheDocument();
  await userEvent.click(row);
  expect(sessionRecording).toHaveBeenCalledWith("pv_1", SESSION);
  const frame = (await screen.findByTitle("The page as its reviewer had it")) as HTMLIFrameElement;
  await waitFor(() => expect(frame.contentDocument?.body.textContent).toBe("Payment failed"));

  await userEvent.click(screen.getByRole("button", { name: "Note this moment" }));
  await userEvent.type(screen.getByRole("textbox", { name: "Feedback" }), "The pay button fails");
  await userEvent.click(screen.getByRole("button", { name: "Post on the pull request" }));
  await screen.findByText(/Posted on the pull request/);
  const body = vi.mocked(codeApi.submitReview).mock.calls[0][1].body ?? "";
  expect(body).toContain("`/checkout`");
  expect(body).toContain("The pay button fails");
  // The moment shown: the session opens on its own (6 s on its clock).
  expect(previewsApi.attachSession).toHaveBeenCalledWith("pv_1", "rev_9", SESSION, 6000);
});
