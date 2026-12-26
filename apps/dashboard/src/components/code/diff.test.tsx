import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { codeApi, type Thread } from "@/lib/code-api";
import { withFirst } from "@/lib/diff-later";
import { diffPrint } from "@/lib/diff-viewed";
import { changesetFiles } from "@/lib/repo-data";
import { fileDiff, thread } from "@/test/fixtures";
import { DiffViewer, type DiffReview } from "./diff";
import { useState } from "react";
import { selectionLabel, type LineSelection } from "@/lib/review";

// PATCH (fixtures): ctx 1/1 "const a = 1;", del old 2 "const b = 2;", add new 2 "const b = 3;",
// add new 3 "const c = 4;", ctx 3/4 "export { a };".

/** The diff row whose code cell reads `text`, coloured by now or not. */
function row(text: string) {
  const cell = [...document.querySelectorAll("[data-l]")].find((el) => el.textContent === text);
  return cell!.closest("tr")!;
}

/** The diff row a thread card sits under (unified: the row before the card's row). */
function rowAbove(id: string) {
  const card = document.getElementById(`thread-${id}`)!;
  return card.closest("tr")!.previousElementSibling as HTMLTableRowElement;
}

const view = (threads: Thread[], extra: Partial<DiffReview> = {}, files = [fileDiff()]) =>
  render(<DiffViewer files={files} review={{ threads, ...extra }} />);

describe("DiffViewer: threads in a unified diff", () => {
  it("puts each thread under the row of its last line, on its side", () => {
    view([
      thread({ id: "new2", line: 2, start_line: 2, body: "on the new b" }),
      thread({ id: "old2", side: "old", line: 2, start_line: 2, body: "on the old b" }),
      thread({ id: "range", line: 3, start_line: 2, body: "on b and c" }),
      thread({ id: "ctxNew", line: 4, start_line: 4, body: "on export, new side" }),
      thread({ id: "ctxOld", side: "old", line: 3, start_line: 3, body: "on export, old side" }),
    ]);
    expect(rowAbove("new2")).toBe(row("const b = 3;"));
    expect(rowAbove("old2")).toBe(row("const b = 2;"));
    expect(rowAbove("range")).toBe(row("const c = 4;"));
    // A context line is on both sides: both threads sit under it, in one cell.
    expect(rowAbove("ctxNew")).toBe(row("export { a };"));
    expect(rowAbove("ctxOld")).toBe(row("export { a };"));
    expect(document.getElementById("thread-ctxNew")!.parentElement).toBe(document.getElementById("thread-ctxOld")!.parentElement);
    expect(screen.getByText("on b and c")).toBeInTheDocument();
  });

  it("folds outdated threads behind a toggle", async () => {
    view([thread({ id: "old", outdated: true, body: "was wrong" })]);
    expect(document.getElementById("thread-old")).toBeNull();
    const toggle = screen.getByRole("button", { name: /1 thread on lines that changed since/ });
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    await userEvent.click(toggle);
    expect(toggle).toHaveAttribute("aria-expanded", "true");
    const card = document.getElementById("thread-old")!;
    expect(card).toHaveTextContent("outdated");
    expect(card).toHaveTextContent("was wrong");
  });

  it("a moved file says it's unchanged only when it is, never when its changes were left out", () => {
    const moved = { change: "renamed" as const, old_path: "was.txt" };
    const { rerender } = render(<DiffViewer files={[fileDiff({ ...moved, path: "now.txt", patch: "" })]} review={{ threads: [] }} />);
    expect(screen.getByText("Moved without changes")).toBeInTheDocument();
    rerender(<DiffViewer files={[fileDiff({ ...moved, path: "now.txt", patch: null })]} review={{ threads: [] }} />);
    expect(screen.queryByText("Moved without changes")).toBeNull();
    expect(screen.getByText("Diff too large to show")).toBeInTheDocument();
  });

  it("a collapsed large file opens when it has threads; binary and huge files say so", () => {
    const big = { path: "big.txt", patch: `@@ -1,500 +1,500 @@\n${Array.from({ length: 500 }, (_, i) => ` line ${i}`).join("\n")}` };
    render(
      <DiffViewer
        files={[fileDiff(big), fileDiff({ path: "logo.png", binary: true, patch: null }), fileDiff({ path: "gen.json", patch: null })]}
        review={{ threads: [] }}
      />,
    );
    expect(screen.queryByText("line 0")).toBeNull();
    expect(screen.getByText("Binary file")).toBeInTheDocument();
    expect(screen.getByText("Diff too large to show")).toBeInTheDocument();
    render(
      <DiffViewer
        files={[fileDiff(big)]}
        review={{ threads: [thread({ path: "big.txt", line: 3, start_line: 3 }), thread({ id: "far", path: "big.txt", line: 481, start_line: 481, body: "far down" })] }}
      />,
    );
    expect(screen.getByText("line 2")).toBeInTheDocument();
    // Only rows near the viewport are rendered, but a thread's rows always are.
    expect(screen.queryByText("line 300")).toBeNull();
    expect(rowAbove("far")).toBe(row("line 480"));
  });
});


describe("DiffViewer: find", () => {
  it("finds a row a folded big file hasn't drawn, counts, steps and opens the file at it", async () => {
    const big = { path: "big.txt", patch: `@@ -1,500 +1,500 @@\n${Array.from({ length: 500 }, (_, i) => ` line ${i}`).join("\n")}` };
    render(<DiffViewer files={[fileDiff(), fileDiff(big)]} />);
    expect(screen.queryByText("line 480")).toBeNull();
    await userEvent.click(screen.getByText("const a = 1;"));
    await userEvent.keyboard("{Control>}f{/Control}");
    const field = screen.getByRole("textbox", { name: "Find in diff" });
    await userEvent.type(field, "line 48");
    // line 48 and 480–489.
    expect(await screen.findByText("1 of 11")).toBeInTheDocument();
    await userEvent.keyboard("{ArrowUp}");
    expect(screen.getByText("11 of 11")).toBeInTheDocument();
    expect(await screen.findByText("line 489")).toBeInTheDocument();
    await userEvent.keyboard("{Escape}");
    expect(screen.queryByRole("textbox", { name: "Find in diff" })).toBeNull();
  });
});

describe("DiffViewer: a file's header", () => {
  it("leads to the file at the diff's revision (not a deleted one)", () => {
    render(<DiffViewer files={[fileDiff(), { ...fileDiff(), path: "gone.ts", change: "deleted" }]} at={{ repo: "acme/web", rev: "cs_head" }} />);
    const views = screen.getAllByRole("link", { name: /^View .* at this revision$/ });
    expect(views.map((a) => a.getAttribute("href"))).toEqual([`/acme/web/blob/cs_head/${fileDiff().path}`]);
    expect(screen.getAllByRole("button", { name: /^Copy the path / })).toHaveLength(2);
  });
});

describe("DiffViewer: Show all lines", () => {
  it("shows the file whole, finds in the lines it shows, and goes back to the changes", async () => {
    const text = Array.from({ length: 15 }, (_, i) => (i === 10 ? "ELEVEN" : `l${i + 1}`)).join("\n") + "\n";
    const blob = vi.spyOn(codeApi, "blob").mockResolvedValue({ bytes: new TextEncoder().encode(text), changeset: "cs_head" });
    render(<DiffViewer files={[fileDiff({ patch: "@@ -10,3 +10,3 @@\n l10\n-eleven\n+ELEVEN\n l12" })]} at={{ repo: "acme/web", rev: "cs_head" }} />);
    expect(screen.queryByText("l3")).toBeNull();
    const toggle = screen.getByRole("button", { name: /^Show all lines of / });
    await userEvent.click(toggle);
    expect(await screen.findByText("l3")).toBeInTheDocument();
    expect(blob).toHaveBeenCalledWith("acme/web", "cs_head", fileDiff().path);
    expect(toggle).toHaveAttribute("aria-pressed", "true");
    expect(toggle).toHaveFocus();
    // Find reads the rows shown: l1, l10, l12 to l15 (the changes alone hold two).
    await userEvent.click(screen.getByText("l3"));
    await userEvent.keyboard("{Control>}f{/Control}");
    await userEvent.type(screen.getByRole("textbox", { name: "Find in diff" }), "l1");
    expect(await screen.findByText("1 of 6")).toBeInTheDocument();
    await userEvent.keyboard("{Escape}");
    await userEvent.click(toggle);
    expect(screen.queryByText("l3")).toBeNull();
    expect(toggle).toHaveAttribute("aria-pressed", "false");
    blob.mockRestore();
  });
});

describe("DiffViewer: a gap's lines, twenty at a time", () => {
  it("reads the file once, shows twenty lines from either end, then the few left", async () => {
    const text = Array.from({ length: 60 }, (_, i) => `n${i + 1}`).join("\n") + "\n";
    const blob = vi.spyOn(codeApi, "blob").mockResolvedValue({ bytes: new TextEncoder().encode(text), changeset: "cs_head" });
    render(<DiffViewer files={[fileDiff({ patch: "@@ -27,7 +27,7 @@\n n27\n n28\n n29\n-o30\n+n30\n n31\n n32\n n33" })]} at={{ repo: "acme/web", rev: "cs_head" }} />);
    await userEvent.click(screen.getByRole("button", { name: /^Show 20 more lines above the change below/ }));
    expect(await screen.findByText("n7")).toBeInTheDocument();
    expect(screen.queryByText("n6")).toBeNull();
    // Below the last change: known once the file's read.
    await userEvent.click(screen.getByRole("button", { name: /^Show 20 more lines below the change above/ }));
    expect(screen.getByText("n53")).toBeInTheDocument();
    expect(screen.queryByText("n54")).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: /^Show 6 hidden lines/ }));
    expect(screen.getByText("n1")).toBeInTheDocument();
    expect(blob).toHaveBeenCalledTimes(1);
    blob.mockRestore();
  });
});

describe("DiffViewer: a link to a file", () => {
  it("opens at the file a #diff-<path> link names, once it's drawn", async () => {
    window.history.replaceState(null, "", `#diff-${encodeURIComponent("src/b c.ts")}`);
    const seen: string[] = [];
    const spy = vi.spyOn(Element.prototype, "scrollIntoView").mockImplementation(function (this: Element) {
      seen.push(this.id);
    });
    render(<DiffViewer files={[fileDiff(), fileDiff({ path: "src/b c.ts" })]} />);
    await waitFor(() => expect(seen).toContain("diff-src/b c.ts"));
    spy.mockRestore();
    window.history.replaceState(null, "", "#");
  });

  it("opens a line link's file at its lines, highlighted; a line number is a link that marks its line", async () => {
    const big = { path: "big.txt", patch: `@@ -1,500 +1,500 @@\n${Array.from({ length: 500 }, (_, i) => ` line ${i}`).join("\n")}` };
    window.history.replaceState(null, "", "#diff-big.txt:R481-R483");
    const scrolled = vi.spyOn(Element.prototype, "scrollIntoView");
    render(<DiffViewer lineLinks files={[fileDiff(), fileDiff(big)]} />);
    // Folded (500 lines) and drawn only near the viewport: it opens, and the lines are drawn.
    expect(await screen.findByText("line 480")).toBeInTheDocument();
    const marked = (text: string) => row(text).className.includes("bg-accent/10");
    expect([marked("line 479"), marked("line 480"), marked("line 482"), marked("line 483")]).toEqual([false, true, true, false]);

    const app = within(document.getElementById(`diff-${fileDiff().path}`)!);
    expect(app.getByRole("link", { name: "Link to line 2" })).toHaveAttribute("href", `#diff-${encodeURIComponent(fileDiff().path)}:R2`);
    // A click marks the line where the reader is: no jump, though a link was followed before.
    // Let the initial link finish scrolling to its line before observing the click.
    await waitFor(() => expect(scrolled).toHaveBeenCalledWith({ block: "center" }));
    scrolled.mockClear();
    await userEvent.click(app.getByRole("link", { name: "Link to line 2" }));
    await new Promise((r) => requestAnimationFrame(r));
    expect(scrolled).not.toHaveBeenCalled();
    scrolled.mockRestore();
    expect(window.location.hash).toBe(`#diff-${encodeURIComponent(fileDiff().path)}:R2`);
    const user = userEvent.setup();
    await user.keyboard("{Shift>}");
    await user.click(app.getByRole("link", { name: "Link to line 3" }));
    await user.keyboard("{/Shift}");
    expect(window.location.hash).toBe(`#diff-${encodeURIComponent(fileDiff().path)}:R2-R3`);
    expect([marked("const b = 3;"), marked("const c = 4;"), marked("const b = 2;")]).toEqual([true, true, false]);
    window.history.replaceState(null, "", "#");
  });
});

describe("DiffViewer: a link to a folded line", () => {
  it("shows every line of the file to open at an unchanged line the diff folds away", async () => {
    const text = Array.from({ length: 15 }, (_, i) => (i === 10 ? "ELEVEN" : `l${i + 1}`)).join("\n") + "\n";
    const blob = vi.spyOn(codeApi, "blob").mockResolvedValue({ bytes: new TextEncoder().encode(text), changeset: "cs_head" });
    // Asked how big it is first: only a file small enough is read for one line.
    const head = vi.spyOn(codeApi, "blobHead").mockResolvedValue({ size: text.length, changeset: "cs_head" });
    window.history.replaceState(null, "", `#diff-${encodeURIComponent(fileDiff().path)}:R3`);
    render(<DiffViewer lineLinks files={[fileDiff({ patch: "@@ -10,3 +10,3 @@\n l10\n-eleven\n+ELEVEN\n l12" })]} at={{ repo: "acme/web", rev: "cs_head" }} />);
    expect(await screen.findByText("l3")).toBeInTheDocument();
    expect(row("l3").className).toContain("bg-accent/10");
    expect(blob).toHaveBeenCalledTimes(1);
    blob.mockRestore();
    head.mockRestore();
    window.history.replaceState(null, "", "#");
  });
});

describe("DiffViewer: Load diff", () => {
  it("diffs a file the server didn't, from both sides read here, once asked", async () => {
    const texts: Record<string, string> = { cs_base: "a\nb\nc\n", cs_head: "a\nB\nc\n" };
    const head = vi.spyOn(codeApi, "blobHead").mockResolvedValue({ size: 6, changeset: "cs_head" });
    const blob = vi.spyOn(codeApi, "blob").mockImplementation(async (_r, rev) => ({ bytes: new TextEncoder().encode(texts[rev]), changeset: rev }));
    render(<DiffViewer files={[fileDiff({ path: "gen.json", patch: null, additions: 1, deletions: 1 })]} at={{ repo: "acme/web", rev: "cs_head", base: "cs_base" }} />);
    expect(screen.queryByText("B")).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "Load diff" }));
    expect(await screen.findByText("B")).toBeInTheDocument();
    expect(row("B").className).toContain("bg-ok/10");
    expect(blob.mock.calls.map((c) => c[1]).sort()).toEqual(["cs_base", "cs_head"]);
    head.mockRestore();
    blob.mockRestore();
  });
});

describe("DiffViewer: a link to a comment", () => {
  it("opens at the thread a notification's #<comment id> names", async () => {
    window.history.replaceState(null, "", "#cmt_target");
    const t = thread({ id: "thr_far", body: "here" });
    t.comments[0] = { ...t.comments[0], id: "cmt_target" };
    view([thread({ id: "thr_other" }), t]);
    expect(await screen.findByText("here")).toBeInTheDocument();
    expect(document.getElementById("thread-thr_far")!.className).toContain("border-accent");
    expect(document.getElementById("thread-thr_other")!.className).not.toContain("border-accent");
    window.history.replaceState(null, "", "#");
  });
});

describe("DiffViewer: Viewed", () => {
  it("folds a file marked Viewed, counts it, and remembers it for the pull request", async () => {
    localStorage.clear();
    const { unmount } = render(<DiffViewer files={[fileDiff()]} viewedScope="chg_1" />);
    expect(screen.getByText(/0 \/ 1 viewed/)).toBeTruthy();
    await userEvent.click(screen.getByRole("checkbox", { name: /^Viewed / }));
    expect(screen.getByText(/1 \/ 1 viewed/)).toBeTruthy();
    expect(screen.queryByText("const c = 4;")).toBeNull();
    unmount();
    render(<DiffViewer files={[fileDiff()]} viewedScope="chg_1" />);
    expect(screen.getByRole("checkbox", { name: /^Viewed / })).toBeChecked();
    expect(screen.queryByText("const c = 4;")).toBeNull();
  });
});

describe("DiffViewer: Viewed with roll", () => {
  it("meets roll's marks, sends its own once, and keeps a mark taken off elsewhere off", async () => {
    localStorage.clear();
    const files = ["src/a.ts", "src/b.ts"].map((path) => ({ ...fileDiff(), path }));
    const print = diffPrint(files[0]);
    localStorage.setItem("roll.viewed.chg_9", JSON.stringify({ "src/b.ts": print }));
    let there: Record<string, string> = { "src/a.ts": print };
    const mark = vi.fn(async (path: string, at: string | null) => {
      if (at) there = { ...there, [path]: at };
      else delete there[path];
    });
    const sync = { read: async () => ({ ...there }), mark };
    const { unmount } = render(<DiffViewer files={files} viewedScope="chg_9" viewedSync={sync} />);
    await screen.findByText(/2 \/ 2 viewed/);
    expect(mark).toHaveBeenCalledWith("src/b.ts", print);
    unmount();
    // Taken off in another browser: this one's copy doesn't bring it back.
    delete there["src/b.ts"];
    mark.mockClear();
    render(<DiffViewer files={files} viewedScope="chg_9" viewedSync={sync} />);
    await screen.findByText(/1 \/ 2 viewed/);
    expect(mark).not.toHaveBeenCalled();
    await userEvent.click(screen.getAllByRole("checkbox", { name: /^Viewed / })[1]);
    expect(mark).toHaveBeenCalledWith("src/b.ts", print);
  });
});

describe("DiffViewer: Viewed that didn't reach roll", () => {
  it("keeps a mark whose send failed, and sends it again when the page meets roll next", async () => {
    localStorage.clear();
    const files = [{ ...fileDiff(), path: "src/a.ts" }];
    const print = diffPrint(files[0]);
    let down = true;
    let there: Record<string, string> = {};
    const mark = vi.fn(async (path: string, at: string | null) => {
      if (down) throw new Error("offline");
      if (at) there = { ...there, [path]: at };
    });
    const sync = { read: async () => ({ ...there }), mark };
    const { unmount } = render(<DiffViewer files={files} viewedScope="chg_7" viewedSync={sync} />);
    await screen.findByText(/0 \/ 1 viewed/);
    await userEvent.click(screen.getByRole("checkbox", { name: /^Viewed / }));
    await waitFor(() => expect(mark).toHaveBeenCalledWith("src/a.ts", print));
    unmount();
    // roll never took it: the next visit still shows it, and sends it again.
    down = false;
    mark.mockClear();
    render(<DiffViewer files={files} viewedScope="chg_7" viewedSync={sync} />);
    await screen.findByText(/1 \/ 1 viewed/);
    await waitFor(() => expect(there).toEqual({ "src/a.ts": print }));
  });
});

describe("DiffViewer: a comment on the whole file", () => {
  it("opens the composer for the file, and shows a file's thread under its header", async () => {
    const { emptyPending } = await import("@/lib/review");
    function Page() {
      const [selection, setSelection] = useState<LineSelection | null>(null);
      const review: DiffReview = {
        threads: [thread({ id: "thr_f", path: "src/app.ts", line: 0, start_line: 0, body: "split this file?" })],
        compose: {
          selection,
          onSelect: setSelection,
          pending: emptyPending("chg_1", 1),
          renderComposer: (sel) => <p>composing {selectionLabel(sel)}</p>,
          renderDraft: () => null,
        },
      };
      return <DiffViewer files={[fileDiff()]} review={review} />;
    }
    render(<Page />);
    expect(screen.getByText("split this file?")).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: `Comment on ${fileDiff().path}` }));
    expect(screen.getByText("composing the whole file")).toBeTruthy();
  });
});

describe("DiffViewer: Files", () => {
  it("lists every file of a longer diff, each a jump to it", async () => {
    const files = ["src/a.ts", "src/b.ts", "README.md"].map((path) => ({ ...fileDiff(), path }));
    const to = vi.fn();
    Element.prototype.scrollIntoView = to;
    render(<DiffViewer files={files} />);
    await userEvent.click(screen.getByRole("button", { name: "Files" }));
    const list = screen.getByRole("list", { name: "Files changed" });
    expect(within(list).getAllByRole("button")).toHaveLength(3);
    await userEvent.click(within(list).getByRole("button", { name: /README\.md/ }));
    expect(to).toHaveBeenCalledOnce();
  });
});

describe("DiffViewer: review keys", () => {
  it("marks the file at the top Viewed with v, and steps files with j", async () => {
    localStorage.clear();
    const files = ["src/a.ts", "src/b.ts", "src/c.ts"].map((path) => ({ ...fileDiff(), path }));
    const to = vi.fn();
    Element.prototype.scrollIntoView = to;
    // Headers down the page: a.ts at the top, b.ts and c.ts below the fold.
    const real = Element.prototype.getBoundingClientRect;
    Element.prototype.getBoundingClientRect = function (this: Element) {
      const at = ["diff-src/a.ts", "diff-src/b.ts", "diff-src/c.ts"].indexOf(this.id);
      return at < 0 ? real.call(this) : ({ top: at * 900 } as DOMRect);
    };
    render(<DiffViewer files={files} viewedScope="chg_2" />);
    await userEvent.keyboard("v");
    expect(screen.getByRole("checkbox", { name: "Viewed src/a.ts" })).toBeChecked();
    await userEvent.keyboard("j");
    expect(to.mock.contexts.at(-1)).toHaveProperty("id", "diff-src/b.ts");
    Element.prototype.getBoundingClientRect = real;
  });
});

describe("DiffViewer: a large diff", () => {
  // 40 files of 100 lines: past what's drawn whole, and with `long` lines past what's sent whole.
  const name = (i: number) => `src/f${String(i).padStart(2, "0")}.ts`;
  const many = (long = 0) =>
    Array.from({ length: 40 }, (_, i) =>
      fileDiff({ path: name(i), additions: 100, deletions: 0, patch: `@@ -1,1 +1,100 @@\n${Array.from({ length: 100 }, (_, k) => `+file ${i} line ${k + 1}${"x".repeat(long)}`).join("\n")}` }),
    );
  const box = (i: number) => document.getElementById(`diff-${name(i)}`)!;
  const rows = (i: number) => box(i).querySelectorAll("[data-l]").length;

  /** An IntersectionObserver the test speaks for. */
  const watching = new Map<Element, Set<() => void>>();
  const near = (el: Element) => act(() => [...(watching.get(el) ?? [])].forEach((say) => say()));
  const watch = () =>
    vi.stubGlobal(
      "IntersectionObserver",
      class {
        off: (() => void)[] = [];
        constructor(readonly report: (e: { target: Element; isIntersecting: boolean; boundingClientRect: DOMRect }[]) => void) {}
        observe(el: Element) {
          const say = () => this.report([{ target: el, isIntersecting: true, boundingClientRect: el.getBoundingClientRect() }]);
          watching.set(el, (watching.get(el) ?? new Set()).add(say));
          this.off.push(() => watching.get(el)?.delete(say));
        }
        unobserve() {}
        disconnect() {
          for (const off of this.off) off();
        }
      },
    );
  afterEach(() => {
    watching.clear();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    window.history.replaceState(null, "", "#");
  });

  it("draws its first files, and each other one when it comes near the screen", () => {
    watch();
    render(<DiffViewer files={many()} />);
    expect(rows(0)).toBeGreaterThan(0);
    expect(rows(30)).toBe(0);
    // Its name, its counts and as much room as its 101 rows take.
    expect(box(30)).toHaveTextContent("src/f30.ts");
    expect(box(30)).toHaveTextContent("+100");
    expect((box(30).lastElementChild as HTMLElement).style.height).toBe("2020px");
    near(box(30));
    expect(rows(30)).toBeGreaterThan(0);
    expect(rows(29)).toBe(0);
  });

  it("finds in every file, reading once the ones its page left for later", async () => {
    const files = many(100);
    const sent = withFirst(files);
    expect(sent[0].patch).toBe(files[0].patch);
    expect(sent[39].patch).toBeNull();
    const rest = vi.fn(async () => files);
    render(<DiffViewer lineLinks files={sent} rest={rest} />);
    expect(rest).not.toHaveBeenCalled();
    // Anywhere on the page: the browser's own find would miss what isn't drawn.
    fireEvent.keyDown(document.body, { key: "f", ctrlKey: true });
    await userEvent.type(await screen.findByRole("textbox", { name: "Find in diff" }), "file 39 line 77");
    expect(await screen.findByText("1 of 1")).toBeInTheDocument();
    await waitFor(() => expect(box(39)).toHaveTextContent("file 39 line 77"));
    expect(rest).toHaveBeenCalledOnce();
  });

  it("reads the ones left for later as nobody when the saved token has stopped working", async () => {
    const files = many(100);
    localStorage.setItem("roll.code.token", "rlc_gone");
    const asked = vi.fn(async (_url: string, init?: RequestInit) =>
      new Headers(init?.headers).has("authorization") ? Response.json({ error: "unauthorized" }, { status: 401 }) : Response.json({ files }),
    );
    vi.stubGlobal("fetch", asked);
    render(<DiffViewer lineLinks files={withFirst(files)} rest={() => changesetFiles("acme/web", "cs_1")} />);
    fireEvent.keyDown(document.body, { key: "f", ctrlKey: true });
    await userEvent.type(await screen.findByRole("textbox", { name: "Find in diff" }), "file 39 line 77");
    expect(await screen.findByText("1 of 1")).toBeInTheDocument();
    expect(asked.mock.calls.filter(([url]) => url.endsWith("/repos/acme/web/changesets/cs_1"))).toHaveLength(2);
  });

  it("leaves the browser's find alone where the diff is drawn whole", () => {
    render(<DiffViewer lineLinks files={many().slice(0, 10)} />);
    expect(rows(9)).toBeGreaterThan(0);
    fireEvent.keyDown(document.body, { key: "f", ctrlKey: true });
    expect(screen.queryByRole("textbox", { name: "Find in diff" })).toBeNull();
  });

  it("goes to a linked line's file at once, and to the line when it's read", async () => {
    const files = many(100);
    let answer = (_: typeof files) => {};
    const seen: string[] = [];
    vi.spyOn(Element.prototype, "scrollIntoView").mockImplementation(function (this: Element) {
      seen.push(this.id || this.querySelector<HTMLElement>("[data-l]")?.dataset.l || "");
    });
    window.history.replaceState(null, "", `#diff-${encodeURIComponent(name(35))}:R90`);
    render(<DiffViewer lineLinks files={withFirst(files)} rest={() => new Promise((r) => (answer = r))} />);
    await waitFor(() => expect(seen).toEqual([`diff-${name(35)}`]));
    expect(within(box(35)).getByText("Reading…")).toBeInTheDocument();
    await act(async () => answer(files));
    await waitFor(() => expect(seen).toEqual([`diff-${name(35)}`, "35:90"]));
  });

  it("shows a comment in a file that comes later, and Try again when it couldn't be read", async () => {
    const files = many(100);
    const rest = vi.fn().mockRejectedValueOnce(new Error("busy")).mockResolvedValue(files);
    render(<DiffViewer files={withFirst(files)} rest={rest} review={{ threads: [thread({ id: "late", path: name(38), line: 95, start_line: 95, body: "look here" })] }} />);
    await userEvent.keyboard("n");
    await userEvent.click(await within(box(38)).findByRole("button", { name: "Try again" }));
    expect(await within(box(38)).findByText("look here")).toBeInTheDocument();
    expect(rowAbove("late")).toHaveTextContent("file 38 line 95");
    expect(rest).toHaveBeenCalledTimes(2);
  });
});
