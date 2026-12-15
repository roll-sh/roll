import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import type { NoteRecording } from "@/lib/preview-recording";
import { flowRecording, noteRecording, previewsApi, sessionRecording, type PreviewFlow } from "@/lib/previews-api";
import { Flows } from "./preview-flows";
import { NoteReplay, SessionReplay } from "./preview-replay";

vi.mock("@/lib/previews-api", async (orig) => {
  const real = await orig<typeof import("@/lib/previews-api")>();
  return { ...real, noteRecording: vi.fn(), sessionRecording: vi.fn(), flowRecording: vi.fn(), previewsApi: { ...real.previewsApi, flows: vi.fn() } };
});

const ORIGIN = "https://web-pr7-shop.preview.roll.site";

// jsdom leaves a `srcdoc` frame on about:blank: stand in for the browser, which loads it (the
// player builds in no document but its own, policy first).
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

/** A recording as a recorder that left everything in would send it (a fork's page's code can):
 * scripts, handlers, a `javascript:` link, a redirect, a frame, and things to load from another
 * host, in the snapshot and again in a mutation. */
const hostile: NoteRecording = {
  note: "rv_9",
  origin: ORIGIN,
  recording: {
    v: 1,
    path: "/checkout",
    at: 5000,
    events: [
      {
        k: "snap",
        t: 0,
        w: 1280,
        h: 800,
        x: 0,
        y: 0,
        nodes: [
          { i: 1, p: 0, n: "html", a: { lang: "en", onload: "steal()" } },
          { i: 2, p: 1, n: "head" },
          { i: 3, p: 2, n: "meta", a: { "http-equiv": "refresh", content: "0;url=https://evil.example/" } },
          { i: 4, p: 2, n: "script", a: { src: "https://evil.example/x.js" } },
          { i: 5, p: 4, x: "steal()" },
          { i: 6, p: 2, n: "link", a: { rel: "stylesheet", href: "https://evil.example/x.css" } },
          { i: 7, p: 2, n: "link", a: { rel: "stylesheet", href: "/app.css" } },
          { i: 8, p: 1, n: "body" },
          { i: 9, p: 8, n: "h1" },
          { i: 10, p: 9, x: "Checkout" },
          { i: 11, p: 8, n: "img", a: { src: "https://evil.example/pixel.gif", onerror: "steal()", alt: "cart" } },
          { i: 12, p: 8, n: "img", a: { src: "/logo.png" } },
          { i: 13, p: 8, n: "a", a: { href: " java\tscript:steal()", id: "pay" } },
          { i: 14, p: 8, n: "iframe", a: { src: "https://evil.example/", srcdoc: "<script>steal()</script>" } },
          { i: 15, p: 8, n: "form", a: { action: "https://evil.example/post" } },
          { i: 16, p: 15, n: "input", a: { value: "•••••••", formaction: "https://evil.example/post" } },
        ],
      },
      { k: "mut", t: 1000, add: [{ i: 20, p: 8, n: "script" }, { i: 21, p: 20, x: "steal()" }, { i: 22, p: 8, n: "p" }, { i: 23, p: 22, x: "Paid" }], attr: [[9, "onclick", "steal()"], [12, "src", "//evil.example/later.png"]] },
      { k: "click", t: 2000, x: 40, y: 60 },
    ],
  },
};

/** The player strips what a recorder let through: nothing in the frame runs, redirects, or asks
 * any host but the preview's own for anything; what the page looked like stays. */
it("plays a recording with everything active stripped, in a frame where nothing runs", async () => {
  vi.mocked(noteRecording).mockResolvedValue(hostile);
  render(<NoteReplay previewId="pv_1" note="rv_9" />);
  await userEvent.click(screen.getByText("What they did on the page before it"));
  const frame = (await screen.findByTitle("The page as its reviewer had it")) as HTMLIFrameElement;
  // No script may run in it, and its policy allows none and no other host.
  expect(frame.getAttribute("sandbox")).toBe("allow-same-origin");
  expect(frame.getAttribute("srcdoc")).toContain(`default-src 'none'; script-src 'none'; img-src ${ORIGIN} data:;`);
  await waitFor(() => expect(frame.contentDocument?.body.textContent).toContain("Paid"));
  const doc = frame.contentDocument!;
  expect(doc.body.textContent).toBe("CheckoutPaid");
  const markup = doc.documentElement.outerHTML;
  for (const gone of ["<script", "steal()", "evil.example", "onerror", "onclick", "onload", "refresh", "srcdoc", "formaction", "<iframe", "javascript"]) expect(markup, gone).not.toContain(gone);
  // The page's own things stay, asked of its own origin only (a stylesheet's link isn't one:
  // styles come inlined in the recording).
  expect(doc.querySelector("link")).toBeNull();
  expect([...doc.querySelectorAll("img")].map((i) => i.getAttribute("src"))).toEqual([null, null]);
  expect(doc.getElementById("pay")?.getAttribute("href")).toBe("#");
  expect(doc.querySelector("input")?.getAttribute("value")).toBe("•••••••");
  // No `<base>` (the dashboard's `base-uri 'self'` refuses one): URLs are resolved as they're set.
  expect(doc.querySelector("base")).toBeNull();
  // It opens on the note's moment, and the scrubber goes back to before the mutation.
  expect(screen.getByLabelText("Where in the replay")).toHaveValue("1000");
});

/** A session's link opens its player at the link's moment, not at its end; "Copy link" copies the
 * session's link at the moment shown, made whole on the dashboard's origin. */
it("opens a linked session at its moment, and copies a link to the moment shown", async () => {
  vi.mocked(sessionRecording).mockResolvedValue({
    session: "pvs_1",
    origin: ORIGIN,
    recording: {
      v: 1,
      path: "/checkout",
      at: 5000,
      events: [
        { k: "snap", t: 0, w: 1280, h: 800, x: 0, y: 0, nodes: [{ i: 1, p: 0, n: "html" }, { i: 2, p: 1, n: "body" }] },
        { k: "error", t: 2500, m: "TypeError: boom" },
      ],
    },
  });
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  render(<SessionReplay previewId="pv_1" session="pvs_1" at={2500} link="/dashboard/projects/prj_1/previews?session=pvs_1&of=pv_1&at=900" />);
  const scrubber = await screen.findByLabelText("Where in the replay");
  await waitFor(() => expect(scrubber).toHaveValue("500"));
  await userEvent.click(screen.getByRole("button", { name: "Copy link" }));
  await waitFor(() => expect(writeText).toHaveBeenCalledWith(`${window.location.origin}/dashboard/projects/prj_1/previews?session=pvs_1&of=pv_1&at=2500`));
});

/** A failed flow's row has "Watch the run": it opens the player on the step the flow failed at,
 * that step marked on the scrubber and current in the timeline with why it failed. */
it("watches a failed flow's run from the step it failed at", async () => {
  const failed: PreviewFlow = {
    id: "pvf_1",
    name: "checkout",
    page: "/",
    steps: [{ click: "#order" }, { text: "Paid" }, "shot"],
    recorded: [{ click: "#order" }, "shot"],
    from: { preview: "pv_1", session: `pvs_${"a".repeat(24)}` },
    by: "ada",
    at: Date.now(),
    changed_by: null,
    changed_at: null,
    version: 1,
    to_give: 0,
    last_run: { preview: "pv_7", head: "cs_abcdef1", at: Date.now(), failed: { step: 2, why: 'text "Paid" isn\'t on the page' }, checkpoints: [{ page: "flow:checkout.1", step: 'text "Paid" isn\'t on the page' }], on_copy: true, recording: true },
  };
  vi.mocked(previewsApi.flows).mockResolvedValue({ flows: [failed, { ...failed, id: "pvf_2", name: "signup", last_run: { ...failed.last_run!, recording: false } }], log: [] });
  vi.mocked(flowRecording).mockResolvedValue({
    flow: "pvf_1",
    preview: "pv_7",
    origin: ORIGIN,
    recording: {
      v: 1,
      path: "/",
      at: 6000,
      events: [
        { k: "snap", t: 0, w: 1280, h: 800, x: 0, y: 0, nodes: [{ i: 1, p: 0, n: "html" }, { i: 2, p: 1, n: "body" }, { i: 3, p: 2, x: "Shop" }] },
        { k: "step", t: 1000, n: 1 },
        { k: "click", t: 1010, x: 40, y: 60 },
        { k: "step", t: 3000, n: 2, why: 'text "Paid" isn\'t on the page' },
        { k: "error", t: 4000, m: "TypeError: boom" },
      ],
    },
  });
  render(<Flows projectId="prj_1" />);
  // Only a run whose recording is kept can be watched.
  expect(await screen.findAllByRole("button", { name: "Watch the run" })).toHaveLength(1);
  await userEvent.click(screen.getByRole("button", { name: "Watch the run" }));
  const scrubber = await screen.findByLabelText("Where in the replay");
  expect(flowRecording).toHaveBeenCalledWith("prj_1", "pvf_1");
  await waitFor(() => expect(scrubber).toHaveValue("500"));
  expect(screen.getByRole("button", { name: "Go to step 2, where it failed" })).toBeInTheDocument();
  expect(screen.getByRole("button", { name: /^0:03 Step: Step 2: text "Paid" isn't on the page$/ })).toHaveAttribute("aria-current", "true");
});
