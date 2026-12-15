import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import * as router from "@tanstack/react-router";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Blame } from "@/lib/code-api";
import { api, resetApi } from "@/test/api";
import { blame, blameRange } from "@/test/fixtures";
import { CodeLines, lineNames } from "./code-lines";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig<typeof import("@/lib/code-api")>()), ...(await import("@/test/api")).apiModule }));

beforeEach(() => resetApi());

const DAY = 86_400;
const now = () => Math.floor(Date.now() / 1000);
const TEXT = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta"].join("\n") + "\n";
const SRC = { repo: "acme/web", rev: "main", path: "src/app.ts" };

/** Three runs: cs_a (1–2), cs_b (3), cs_a again (4–5); line 6 isn't covered. */
function threeRuns(over: Partial<Blame> = {}): Blame {
  const t = now();
  return blame({
    lines: 6,
    ranges: [
      blameRange({ changeset: "cs_bbbbbbbbbbbbbbbb", start: 3, end: 3, author: { name: "grace", email: "g@x.dev", time: t - 2 * DAY }, time: t - 2 * DAY, message: "Tune gamma\n\nbody", before: "cs_parent" }),
      blameRange({ changeset: "cs_aaaaaaaaaaaaaaaa", start: 1, end: 2, author: { name: "ada", email: "a@x.dev", time: t - 3 * DAY }, time: t - 3 * DAY, message: "Start (#12)" }),
      blameRange({ changeset: "cs_aaaaaaaaaaaaaaaa", start: 4, end: 5, author: { name: "ada", email: "a@x.dev", time: t - 3 * DAY }, time: t - 3 * DAY, message: "Start (#12)" }),
    ],
    ...over,
  });
}

/** The blame cell of each code line (the first cell of its row). */
const gutter = () => [...document.querySelectorAll("table.code tbody tr")].map((tr) => tr.querySelector("td")!);
const lineCell = (n: number) => document.getElementById(`L${n}`)!;

describe("CodeLines: the blame gutter", () => {
  it("has no toggle without a blame source, and reads nothing until it's switched on", () => {
    const { unmount } = render(<CodeLines tokens={null} text={TEXT} permalink={null} />);
    expect(screen.queryByRole("button", { name: /Blame/ })).toBeNull();
    unmount();
    render(<CodeLines tokens={null} text={TEXT} permalink={null} blame={SRC} />);
    expect(screen.getByRole("button", { name: /Blame/ })).toHaveAttribute("aria-pressed", "false");
    expect(api.blame).not.toHaveBeenCalled();
    expect(lineCell(1).querySelectorAll("td")).toHaveLength(2);
  });

  it("names the changeset, author and age once at the start of each run", async () => {
    let resolve!: (b: Blame) => void;
    api.blame.mockReturnValue(new Promise((r) => (resolve = r)));
    const u = userEvent.setup();
    render(<CodeLines tokens={null} text={TEXT} permalink={null} blame={SRC} />);
    await u.click(screen.getByRole("button", { name: /Blame/ }));
    expect(screen.getByRole("button", { name: /Blame/ })).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByText("Reading history…")).toBeInTheDocument();
    expect(api.blame).toHaveBeenCalledWith("acme/web", "main", "src/app.ts");
    resolve(threeRuns());
    await waitFor(() => expect(lineCell(1).querySelectorAll("td")).toHaveLength(3));
    expect(screen.queryByText("Reading history…")).toBeNull();

    const cells = gutter();
    expect(cells).toHaveLength(6);
    const shown = cells.map((td) => td.textContent);
    // A run's second line has its message, each `#N` in it linked (GitHub's blame).
    expect(shown).toEqual([
      "cs_aaaaaaaaaaaaada3d ago",
      "Start (#12)",
      "cs_bbbbbbbbbbbbgrace2d ago",
      "cs_aaaaaaaaaaaaada3d ago",
      "Start (#12)",
      "", // line 6: no range covers it
    ]);
    // One link per run, to its changeset, titled with the message's first line and the author; and
    // where the file was there before it, a link to its blame just before (cs_a added the file).
    const links = [cells[0], cells[2], cells[3]].flatMap((td) => [...td.querySelectorAll("a")]);
    expect(links.map((a) => a.getAttribute("href"))).toEqual([
      "/acme/web/changeset/cs_aaaaaaaaaaaaaaaa",
      "/acme/web/changeset/cs_bbbbbbbbbbbbbbbb",
      "/acme/web/blob/cs_parent/src/app.ts?blame=1#L3",
      "/acme/web/changeset/cs_aaaaaaaaaaaaaaaa",
    ]);
    expect(links[1]).toHaveAttribute("title", "Tune gamma\ngrace · cs_bbbbbbbbbbbb");
    expect(links[2]).toHaveAccessibleName("Blame before cs_bbbbbbbbbbbb");
    // The message's `#12` leads to that pull request, the rest of it to the changeset.
    expect(within(cells[1]).getByRole("link", { name: "#12" })).toHaveAttribute("href", "/acme/web/changes/12");
    expect(within(cells[1]).getByRole("link", { name: "Start (" })).toHaveAttribute("href", "/acme/web/changeset/cs_aaaaaaaaaaaaaaaa");
    // Runs alternate bands and get a divider (but not above the first line).
    expect(cells.map((td) => td.hasAttribute("data-band"))).toEqual([false, false, true, false, false, true]);
    expect(cells.map((td) => td.hasAttribute("data-run"))).toEqual([false, false, true, true, false, true]);
    // The code itself is unchanged.
    expect(within(lineCell(3)).getByText("gamma")).toBeInTheDocument();
    expect(screen.queryByText(/History is long|binary files/)).toBeNull();
  });

  it("opens on from an address with ?blame=1", async () => {
    vi.spyOn(router, "useLocation").mockImplementation(((o?: { select?: (l: object) => unknown }) => {
      const l = { pathname: "/acme/web/blob/main/src/app.ts", search: { blame: "1" }, hash: "" };
      return o?.select ? o.select(l) : l;
    }) as typeof router.useLocation);
    api.blame.mockResolvedValue(threeRuns());
    render(<CodeLines tokens={null} text={TEXT} permalink={null} blame={SRC} />);
    expect(screen.getByRole("button", { name: /Blame/ })).toHaveAttribute("aria-pressed", "true");
    await waitFor(() => expect(gutter()[0].textContent).toBe("cs_aaaaaaaaaaaaada3d ago"));
    vi.restoreAllMocks();
  });
});

describe("CodeLines: where a name is defined and used", () => {
  it("opens on ⌘/Ctrl-click of a name, each place a link to its line on the indexed head", async () => {
    api.symbol.mockResolvedValue({
      name: "gamma",
      head: "cs_head",
      definitions: [{ name: "gamma", path: "src/greek.ts", line: 3, kind: "function" }],
      references: [{ path: "src/use.ts", count: 2, lines: [7, 9] }],
      definitions_truncated: false,
      references_truncated: false,
    });
    render(<CodeLines tokens={null} text={TEXT} permalink={null} symbols="acme/web" />);
    const code = lineCell(3).querySelector("td[data-l]")!;
    const text = code.firstChild!;
    (document as unknown as { caretRangeFromPoint: () => unknown }).caretRangeFromPoint = () => ({ startContainer: text, startOffset: 2 });
    fireEvent.click(code, { ctrlKey: true });
    const panel = await screen.findByRole("dialog", { name: "Where gamma is defined and used" });
    expect(api.symbol).toHaveBeenCalledWith("acme/web", "gamma");
    expect(await within(panel).findByRole("link", { name: /src\/greek\.ts:3/ })).toHaveAttribute("href", "/acme/web/blob/cs_head/src/greek.ts#L3");
    expect(within(panel).getByRole("link", { name: /src\/use\.ts/ })).toHaveAttribute("href", "/acme/web/blob/cs_head/src/use.ts#L7");
    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("dialog", { name: /gamma/ })).toBeNull();

    // From the keyboard: a selected name, then r.
    const range = document.createRange();
    range.setStart(text, 0);
    range.setEnd(text, 5);
    window.getSelection()!.removeAllRanges();
    window.getSelection()!.addRange(range);
    fireEvent.keyDown(window, { key: "r" });
    expect(await screen.findByRole("dialog", { name: "Where gamma is defined and used" })).toBeInTheDocument();
    window.getSelection()!.removeAllRanges();
    fireEvent.keyDown(window, { key: "Escape" });

    // From a focused line number: its one name opens at once.
    const number = lineCell(3).querySelector<HTMLElement>("td[data-n] a")!;
    number.focus();
    fireEvent.keyDown(number, { key: "r" });
    expect(await screen.findByRole("dialog", { name: "Where gamma is defined and used" })).toBeInTheDocument();
  });

  it("lists a line's names to choose from when it has several", () => {
    expect(lineNames("const total = add(a, total_count) + id;")).toEqual(["const", "total", "add", "total_count"]);
  });
});

describe("CodeLines: selecting lines", () => {
  it("puts the range in the address, copies its lines from the bar, and clears on Escape", async () => {
    const u = userEvent.setup();
    render(<CodeLines tokens={null} text={TEXT} permalink="/acme/web/blob/cs_1/src/app.ts" />);
    expect(screen.queryByRole("toolbar", { name: "Selected lines" })).toBeNull();
    const number = (n: number) => lineCell(n).querySelector("td[data-n]")!;

    await u.click(number(2));
    expect(window.location.hash).toBe("#L2");
    await u.keyboard("{Shift>}");
    await u.click(number(4));
    await u.keyboard("{/Shift}");
    expect(window.location.hash).toBe("#L2-L4");
    expect([1, 2, 3, 4, 5].map((n) => lineCell(n).hasAttribute("data-selected"))).toEqual([false, true, true, true, false]);

    const bar = screen.getByRole("toolbar", { name: "Selected lines" });
    expect(within(bar).getByText("Lines 2–4")).toBeInTheDocument();
    await u.click(within(bar).getByRole("button", { name: "Copy lines" }));
    expect(await navigator.clipboard.readText()).toBe("beta\ngamma\ndelta");
    await u.click(within(bar).getByRole("button", { name: "Copy permalink" }));
    expect(await navigator.clipboard.readText()).toBe(`${window.location.origin}/acme/web/blob/cs_1/src/app.ts#L2-L4`);

    await u.keyboard("{Escape}");
    expect(window.location.hash).toBe("");
    expect(screen.queryByRole("toolbar", { name: "Selected lines" })).toBeNull();
  });

  it("makes the numbers one tab stop the arrows move along, shift extending the selection", async () => {
    const u = userEvent.setup();
    render(<CodeLines tokens={null} text={TEXT} permalink={null} />);
    const number = (n: number) => lineCell(n).querySelector<HTMLElement>("td[data-n] a")!;
    expect([1, 2, 3, 4, 5, 6].filter((n) => number(n).tabIndex === 0)).toEqual([1]);
    number(1).focus();
    await u.keyboard("{ArrowDown}{ArrowDown}");
    expect(number(3)).toHaveFocus();
    expect(window.location.hash).toBe("");
    await u.keyboard("{Shift>}{ArrowDown}{ArrowDown}{/Shift}");
    expect(number(5)).toHaveFocus();
    expect(window.location.hash).toBe("#L3-L5");
    await u.keyboard("{End}");
    expect(number(6)).toHaveFocus();
    expect([1, 2, 3, 4, 5, 6].filter((n) => number(n).tabIndex === 0)).toEqual([6]);
    // The selection's bar comes before the lines for Tab.
    const bar = screen.getByRole("toolbar", { name: "Selected lines" });
    expect(bar.compareDocumentPosition(number(1)) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("draws a long file's rows near the screen only, and still goes to a line far down", async () => {
    const u = userEvent.setup();
    const long = Array.from({ length: 5000 }, (_, i) => `line ${i + 1}`).join("\n") + "\n";
    render(<CodeLines tokens={null} text={long} permalink={null} />);
    const drawn = () => document.querySelectorAll("table.code tr[id]").length;
    expect(drawn()).toBeLessThan(500);
    await u.keyboard("l");
    await u.type(screen.getByRole("textbox", { name: "Line, 1 to 5000" }), "4200-4210{Enter}");
    expect(window.location.hash).toBe("#L4200-L4210");
    expect(lineCell(4200)).toHaveAttribute("data-selected");
    expect(lineCell(4200).querySelector("td[data-n] a")).toHaveFocus();
    expect(drawn()).toBeLessThan(500);
    window.history.replaceState(null, "", window.location.pathname);
    // ⌘F finds in the file's text, rows it hasn't drawn included, and draws the match's.
    await u.keyboard("{Control>}f{/Control}");
    await u.type(await screen.findByRole("textbox", { name: "Find in file" }), "line 4999");
    expect(await screen.findByText("1 of 1")).toBeInTheDocument();
    expect(lineCell(4999)).toBeInTheDocument();
  });

  it("goes to the line or range asked for with l, and the keyboard goes on from there", async () => {
    const u = userEvent.setup();
    render(<CodeLines tokens={null} text={TEXT} permalink={null} />);
    await u.keyboard("l");
    const box = screen.getByRole("textbox", { name: "Line, 1 to 6" });
    expect(box).toHaveFocus();
    await u.type(box, "5-3{Enter}");
    expect(window.location.hash).toBe("#L3-L5");
    expect(screen.queryByRole("dialog", { name: "Go to line" })).toBeNull();
    expect(lineCell(3).querySelector("td[data-n] a")).toHaveFocus();
    expect([2, 3, 4, 5, 6].map((n) => lineCell(n).hasAttribute("data-selected"))).toEqual([false, true, true, true, false]);
  });
});
