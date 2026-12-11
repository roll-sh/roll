import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { codeApi } from "@/lib/code-api";
import { previewsApi, sessionRecording, type Preview, type ProjectSession, type SessionRecording } from "@/lib/previews-api";
import { ProjectSessions, Sessions } from "./preview-sessions";

vi.mock("@/lib/previews-api", async (orig) => {
  const real = await orig<typeof import("@/lib/previews-api")>();
  return {
    ...real,
    sessionRecording: vi.fn(),
    previewsApi: {
      ...real.previewsApi,
      sessions: vi.fn(),
      projectSessions: vi.fn(),
      attachSession: vi.fn(),
      sessionFilters: vi.fn(async () => ({ filters: [] })),
      saveSessionFilter: vi.fn(),
      deleteSessionFilter: vi.fn(),
    },
  };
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
  // One kept before sessions had a timeline plays as it did, with none beside it.
  expect(screen.queryByRole("region", { name: "Errors and requests" })).toBeNull();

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

/** The project's sessions in one list: filtered as the person picks, each opening the player with
 * its errors and requests beside it; pressing one shows the page at that moment. */
it("filters the project's sessions, and a timeline line seeks the replay to its moment", async () => {
  const row: ProjectSession = {
    id: SESSION,
    by: "ada",
    service: "web",
    path: "/checkout",
    why: ["error"],
    ms: 5000,
    size: 900,
    at: Date.now() - 60_000,
    preview: "pv_1",
    title: "Faster checkout",
    change: "chg_1",
    branch: null,
    number: 7,
    github_pr: 7,
    error: "TypeError: price is undefined",
    errors: 1,
    requests: 1,
  };
  vi.mocked(previewsApi.projectSessions).mockResolvedValue({ sessions: [row], next: null, people: ["ada", "bob"], funnel: null, on: true, days: 3 });
  vi.mocked(sessionRecording).mockResolvedValue({
    ...kept,
    recording: {
      ...kept.recording,
      events: [
        ...kept.recording.events.slice(0, 1),
        { k: "req", t: 1500, method: "POST", path: "/api/pay", status: 502, ms: 1200 },
        ...kept.recording.events.slice(1),
        { k: "error", t: 2100, m: "TypeError: price is undefined" },
      ],
    },
  });
  render(<ProjectSessions projectId="prj_1" previews={[preview]} onOpen={() => {}} />);
  await userEvent.selectOptions(await screen.findByRole("combobox", { name: "Why it was kept" }), "error");
  await waitFor(() => expect(previewsApi.projectSessions).toHaveBeenLastCalledWith("prj_1", expect.objectContaining({ why: "error", limit: 50 })));
  await userEvent.selectOptions(screen.getByRole("combobox", { name: "Person" }), "ada");
  await waitFor(() => expect(previewsApi.projectSessions).toHaveBeenLastCalledWith("prj_1", expect.objectContaining({ why: "error", by: "ada" })));

  await userEvent.click(screen.getByRole("button", { name: /ada on \/checkout, error: TypeError: price is undefined/ }));
  const frame = (await screen.findByTitle("The page as its reviewer had it")) as HTMLIFrameElement;
  await waitFor(() => expect(frame.contentDocument?.body.textContent).toBe("Payment failed"));
  const lines = within(screen.getByRole("region", { name: "Console and network" }));
  await userEvent.click(lines.getByRole("tab", { name: /Network/ }));
  await userEvent.click(lines.getByRole("button", { name: /Request: POST \/api\/pay 502 · 1\.2 s/ }));
  expect(frame.contentDocument?.body.textContent).toBe("Pay now");
  expect(screen.getByRole("slider", { name: "Where in the replay" })).toHaveAttribute("aria-valuetext", "0:01 of 0:05");
  await userEvent.click(lines.getByRole("tab", { name: /Console/ }));
  await userEvent.click(lines.getByRole("button", { name: /Error: TypeError: price is undefined/ }));
  expect(frame.contentDocument?.body.textContent).toBe("Payment failed");
});

/** A funnel of what people did (PostHog's funnels): each step after the one before, up to five,
 * the list's counts of how many of the sessions read reached each, added up as older pages load;
 * and a project's saved filter applied in one pick, the one shown saved by name, and deleted. */
it("asks for a funnel's steps in order, adds its pages' counts, and applies, saves and deletes a saved filter", async () => {
  const page = (funnel: { read: number; reached: number[] } | null, next: string | null) => ({ sessions: [], next, people: [], funnel, on: true, days: 3 });
  vi.mocked(previewsApi.projectSessions).mockImplementation(async (_id, f = {}) => (f.after ? page({ read: 6, reached: [3, 1, 1] }, null) : page(f.did ? { read: 10, reached: [6, 4, 2] } : null, f.did ? "1.pvs_x" : null)));
  const saved = { id: "pvsf_1", name: "Pay then error", filter: { did: "click:#pay", then: ["error"], why: "error" as const }, by: "ada", at: 1 };
  vi.mocked(previewsApi.sessionFilters).mockResolvedValue({ filters: [saved] });
  vi.mocked(previewsApi.saveSessionFilter).mockImplementation(async (_id, name, filter) => ({ filter: { id: "pvsf_2", name, filter, by: "ada", at: 2 } }));
  vi.mocked(previewsApi.deleteSessionFilter).mockResolvedValue(undefined);
  render(<ProjectSessions projectId="prj_1" previews={[preview]} onOpen={() => {}} />);

  await userEvent.selectOptions(await screen.findByRole("combobox", { name: "What they did" }), "visit");
  await userEvent.type(screen.getByRole("textbox", { name: "What they did: visited" }), "/checkout");
  await userEvent.selectOptions(await screen.findByRole("combobox", { name: "Then" }), "click");
  await userEvent.type(screen.getByRole("textbox", { name: "Then: clicked" }), "#pay");
  await userEvent.selectOptions(await screen.findByRole("combobox", { name: "Then, step 3" }), "error");
  await waitFor(() => expect(previewsApi.projectSessions).toHaveBeenLastCalledWith("prj_1", expect.objectContaining({ did: "visit:/checkout", then: ["click:#pay", "error"] })));
  const funnel = within(await screen.findByRole("region", { name: "Funnel" }));
  expect(funnel.getByText(/Of 10 sessions read so far/)).toBeInTheDocument();
  expect(funnel.getAllByRole("listitem").map((li) => li.textContent)).toEqual(["1Visited /checkout6 · 60%", "2Clicked #pay4 · 40%", "3Hit an error2 · 20%"]);
  await userEvent.click(screen.getByRole("button", { name: "Show older sessions" }));
  await waitFor(() => expect(funnel.getByText(/^Of 16 sessions read$/)).toBeInTheDocument());
  expect(funnel.getAllByRole("listitem")[0].textContent).toContain("9 · 56%");

  await userEvent.click(screen.getByRole("button", { name: "Save filter" }));
  await userEvent.type(screen.getByRole("textbox", { name: "Saved filter's name" }), "Checkout funnel{Enter}");
  expect(previewsApi.saveSessionFilter).toHaveBeenCalledWith("prj_1", "Checkout funnel", { did: "visit:/checkout", then: ["click:#pay", "error"] });

  await userEvent.selectOptions(screen.getByRole("combobox", { name: "Saved filters" }), "pvsf_1");
  await waitFor(() => expect(previewsApi.projectSessions).toHaveBeenLastCalledWith("prj_1", expect.objectContaining({ did: "click:#pay", then: ["error"], why: "error" })));
  expect(screen.getByRole("combobox", { name: "Why it was kept" })).toHaveValue("error");
  expect(screen.getByRole("textbox", { name: "What they did: clicked" })).toHaveValue("#pay");
  // It's the project's, gone for everyone: asked first.
  const asked = vi.spyOn(window, "confirm").mockReturnValue(true);
  await userEvent.click(screen.getByRole("button", { name: "Delete this saved filter" }));
  expect(asked).toHaveBeenCalledWith(expect.stringMatching(/^Delete the saved filter "Pay then error"\?/));
  await waitFor(() => expect(previewsApi.deleteSessionFilter).toHaveBeenCalledWith("prj_1", "pvsf_1"));
  asked.mockRestore();
  await waitFor(() => expect(screen.getByRole("combobox", { name: "Saved filters" })).not.toHaveTextContent("Pay then error"));
});
