import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { codeApi } from "@/lib/code-api";
import { callQuiet } from "@/lib/roll-api";
import { OpenCard } from "../open";
import { Settings } from "./settings";

vi.mock("@/lib/roll-api", async (whole) => ({ ...(await whole<object>()), callQuiet: vi.fn() }));
vi.mock("../address", async (whole) => ({ ...(await whole<object>()), usePageAddress: () => ({ asked: {}, go: () => {}, leave: () => {}, link: () => "#" }) }));

const repo = { name: "web", owner: "maya", full_name: "maya/web", description: "The shop", topics: [], visibility: "private", default_branch: "main", land_policy: "queue", land_methods: ["rebase", "squash"], default_land_method: "squash", required_checks: ["unit"] };
const rules = { required_approvals: 2, require_codeowners: true, count_ai_approval: false, block_on_request_changes: true, dismiss_stale: false, require_resolved_threads: false, allow_self_approval: false, auto_approve: [{ paths: ["docs/**"], comment_only: false }] };
const answers: Record<string, unknown> = {
  refs: [{ name: "main" }],
  queue: { settings: { checks: null, change_checks: [], require_change_checks: false, batch_size: 8, timeout_s: 600, auto_revert: true, error: null } },
  "review-settings": { settings: rules, effective: rules, file: null, codeowners: { path: "CODEOWNERS", rules: [{ line: 1, pattern: "*.sql", owners: ["@sam"] }], errors: [] } },
};

Element.prototype.scrollTo = () => {};

/** Everything that changes something: all but the list of sections and the folds, which only open. */
const controls = () => ["switch", "radio", "textbox", "combobox", "button"].flatMap((role) => screen.queryAllByRole(role)).filter((e) => !e.closest("nav") && (!e.hasAttribute("aria-expanded") || e.getAttribute("aria-haspopup")));

it("shows a repository's settings in words to whoever can't change them, with nothing to press but what opens", async () => {
  vi.mocked(callQuiet).mockImplementation(async (path: string) => answers[path.split("/").pop()!] as never);
  const page = (manages: boolean) => (
    <OpenCard value={{ card: { ref: "maya/web", name: "web" }, project: { resources: [] }, can: { change: true, manage: true, contents: true }, usedBy: [], close: () => {} } as never}>
      <Settings repo={repo as never} all={{ ci: {} } as never} builds={false} manages={manages} />
    </OpenCard>
  );
  const shown = render(page(false));
  expect(await screen.findByText("Code owners must approve")).toBeInTheDocument();
  expect(controls()).toEqual([]);
  for (const words of ["The shop", "Private", "After the queue", "Become one", "unit", "docs/**", "Any change", "2"]) expect(screen.getByText(words)).toBeInTheDocument();
  expect(screen.queryByText("Webhooks")).toBeNull();
  fireEvent.click(screen.getByText("CODEOWNERS"));
  expect(await screen.findByText("*.sql")).toBeInTheDocument();
  shown.rerender(page(true));
  expect(controls().length).toBeGreaterThan(10);
});

const shown = (more: object) => (
  <OpenCard value={{ card: { ref: "maya/web", name: "web" }, project: { resources: [] }, can: { change: true, manage: true, contents: true }, usedBy: [], close: () => {} } as never}>
    <Settings repo={repo as never} all={{ ci: {} } as never} builds manages {...more} />
  </OpenCard>
);

it("never makes a repository public with an Undo", async () => {
  vi.mocked(callQuiet).mockImplementation(async (path: string) => answers[path.split("/").pop()!] as never);
  const save = vi.spyOn(codeApi, "updateRepo").mockImplementation(async (_, patch) => ({ ...repo, ...patch }) as never);
  render(shown({ repo: { ...repo, visibility: "public" } }));
  fireEvent.click(await screen.findByRole("radio", { name: "Private" }));
  await waitFor(() => expect(save).toHaveBeenCalledWith("maya/web", { visibility: "private" }));
  expect(await screen.findByText("Only people with access can read it now")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Undo" })).toBeNull();
  // Everything else still has its way back.
  fireEvent.click(screen.getByRole("radio", { name: "At once" }));
  expect(await screen.findByRole("button", { name: "Undo" })).toBeInTheDocument();
});

it("offers no delete while nobody knows which apps are built from it", async () => {
  vi.mocked(callQuiet).mockImplementation(async (path: string) => answers[path.split("/").pop()!] as never);
  const again = vi.fn(async () => {});
  const at = render(shown({ apps: { again } }));
  expect(await screen.findByText("Reading which apps are built from it…")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Delete repository" })).toBeNull();
  at.rerender(shown({ apps: { error: new Error("no"), again } }));
  expect(screen.getByRole("alert")).toHaveTextContent("couldn't read which apps are built from it");
  expect(screen.queryByRole("button", { name: "Delete repository" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Try again" }));
  expect(again).toHaveBeenCalled();
  at.rerender(shown({ apps: { value: [{ id: "svc_1", name: "shop", env: "production", live: null }], again } }));
  expect(screen.getByText(/shop keeps running what it runs now/)).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Delete repository" })).toBeInTheDocument();
});
