import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { Composer } from "./composer";
import { machine, mirrored, project, provider, question, thread } from "@/test/agents";
import { agentsHarness, renderAgents } from "@/test/agents-render";

const commands = (h: ReturnType<typeof agentsHarness>) => h.command.mock.calls.map((c) => c[2]);

describe("Composer", () => {
  it("applies model shortcuts only to the active composer with another conversation pinned", async () => {
    const h = agentsHarness();
    const host = machine();
    renderAgents(
      <>
        <Composer mode={{ kind: "thread", thread: thread({ id: "thr_pin" }), machine: host }} autoFocus={false} />
        <Composer mode={{ kind: "thread", thread: thread(), machine: host }} />
      </>,
      h,
    );
    const [pin, panel] = screen.getAllByRole("textbox", { name: "Message" });
    await userEvent.click(pin);
    await userEvent.keyboard("{Control>}{Shift>}e{/Shift}{/Control}");
    expect(commands(h)).toEqual([{ type: "thread.configure", thread: "thr_pin", effort: "max" }]);
    await userEvent.click(panel);
    await userEvent.keyboard("{Meta>}{Shift>}m{/Shift}{/Meta}");
    const picker = await screen.findByRole("dialog", { name: "Choose a model" });
    await userEvent.click(within(picker).getByRole("button", { name: "Low" }));
    expect(commands(h).at(-1)).toEqual({ type: "thread.configure", thread: "thr_1", effort: "low" });
  });

  it("keeps image paste on an older host, explains unsupported files and sends a screenshot on its own", async () => {
    const h = agentsHarness();
    const old = machine({ info: { ...machine().info!, file_attachments: undefined } });
    renderAgents(<Composer mode={{ kind: "thread", thread: thread(), machine: old }} />, h);
    const box = screen.getByRole("textbox", { name: "Message" });
    fireEvent.paste(box, { clipboardData: { files: [new File(["notes"], "notes.txt")] } });
    expect(screen.getByRole("alert")).toHaveTextContent(/update roll/i);
    const image = new File(["png"], "screen.png", { type: "image/png" });
    fireEvent.paste(box, { clipboardData: { items: [{ kind: "file", getAsFile: () => image }] } });
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.getByRole("button", { name: "Preview screen.png" })).toBeEnabled();
    const editor = screen.getByRole("textbox", { name: "Message" });
    fireEvent.keyDown(editor, { key: "Backspace", repeat: true });
    expect(screen.getByRole("button", { name: "Send" })).toBeEnabled();
    fireEvent.keyDown(editor, { key: "Backspace" });
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
    fireEvent.paste(editor, { clipboardData: { files: [image] } });
    fireEvent.keyDown(editor, { key: "Enter" });
    await waitFor(() => expect(commands(h)).toEqual([{
      type: "message.send", thread: "thr_1", text: "",
      attachments: [{ name: "screen.png", mime: "image/png", data: btoa("png") }],
    }]));
  });

  it("sends with Enter, breaks lines with Shift+Enter", async () => {
    const h = agentsHarness();
    renderAgents(<Composer mode={{ kind: "thread", thread: thread(), machine: machine() }} />, h);
    const box = screen.getByRole("textbox", { name: "Message" });
    await userEvent.type(box, "first line{Shift>}{Enter}{/Shift}second");
    expect(h.command).not.toHaveBeenCalled();
    await userEvent.type(box, "{Enter}");
    await waitFor(() => expect(commands(h)).toEqual([{ type: "message.send", thread: "thr_1", text: "first line\nsecond" }]));
    expect(box).toHaveValue("");
  });

  it("steers a running agent (T3's default follow-up); ⌘/Ctrl queues it, and the button says which", async () => {
    const h = agentsHarness();
    renderAgents(<Composer mode={{ kind: "thread", thread: thread({ status: "running", active_run: "run_1" }), machine: machine() }} />, h);
    const box = screen.getByRole("textbox", { name: "Message" });
    await userEvent.type(box, "only Postgres");
    await userEvent.type(box, "{Enter}");
    await waitFor(() => expect(commands(h).at(-1)).toMatchObject({ type: "message.send", text: "only Postgres", mode: "steer" }));
    await userEvent.type(box, "then run clippy");
    fireEvent.keyDown(window, { key: "Control", ctrlKey: true });
    expect(screen.getByRole("button", { name: "Queue message" })).toBeInTheDocument();
    fireEvent.keyUp(window, { key: "Control", ctrlKey: false });
    fireEvent.keyDown(box, { key: "Enter", ctrlKey: true });
    await waitFor(() => expect(commands(h).at(-1)).toMatchObject({ type: "message.send", text: "then run clippy", mode: "queue" }));
    await userEvent.type(box, "also docs");
    fireEvent.click(screen.getByRole("button", { name: "Steer message" }), { metaKey: true });
    await waitFor(() => expect(commands(h).at(-1)).toMatchObject({ text: "also docs", mode: "queue" }));
  });

  it("answers the agent's questions in T3's panel: 1–9 pick, a choice moves on, the typed text is your own answer", async () => {
    const t = thread({ status: "waiting", active_run: "run_1", pending_requests: 1 });
    const h = agentsHarness({ entities: [mirrored("thread", t, 1), mirrored("request", question(), 2)] });
    renderAgents(<Composer mode={{ kind: "thread", thread: t, machine: machine() }} />, h);
    const panel = screen.getByRole("group", { name: "Questions from the agent" });
    expect(within(panel).getByText("Which database should the test use?")).toBeInTheDocument();
    const box = screen.getByRole("textbox", { name: "Message" });
    // "2" picks Postgres from the empty composer; one choice moves on after 200 ms.
    fireEvent.keyDown(box, { key: "2" });
    expect(within(panel).getByRole("radio", { name: /Postgres/ })).toHaveAttribute("aria-checked", "true");
    expect(await within(panel).findByText("What should run after the fix?")).toBeInTheDocument();
    await userEvent.click(within(panel).getByRole("checkbox", { name: /Clippy/ }));
    await userEvent.type(box, "fmt");
    await userEvent.click(screen.getByRole("button", { name: "Submit answers" }));
    await waitFor(() =>
      expect(commands(h).at(-1)).toEqual({ type: "request.respond", request: "req_2", response: { type: "answers", answers: { db: "Postgres", checks: "Clippy, fmt" } } }),
    );
    // Answered as a response, never sent as a message.
    expect(commands(h).some((c) => c.type === "message.send")).toBe(false);
  });

  it("stops a running thread from an empty composer", async () => {
    const h = agentsHarness();
    renderAgents(<Composer mode={{ kind: "thread", thread: thread({ status: "running" }), machine: machine() }} />, h);
    await userEvent.click(screen.getByRole("button", { name: "Stop generation" }));
    await waitFor(() => expect(commands(h)).toEqual([{ type: "run.interrupt", thread: "thr_1" }]));
  });

  it("starts a thread with the machine's providers, models and a worktree", async () => {
    const h = agentsHarness();
    const onSubmit = vi.fn(async () => {});
    const claude = provider();
    claude.models[0].options.push({ type: "boolean", role: "speed", id: "fastMode", label: "Fast Mode", default: false });
    const m = machine({ info: { ...machine().info!, providers: [provider({ id: "codex", name: "Codex", auth: "missing" }), claude] } });
    renderAgents(<Composer mode={{ kind: "new", project: project(), machine: m }} onSubmit={onSubmit} />, h);
    // The logged-in provider is picked, not the first one.
    await userEvent.click(screen.getByRole("button", { name: /^Model: Opus 5.5/ }));
    await userEvent.click(within(await screen.findByRole("group", { name: "Fast Mode" })).getByRole("button", { name: "Fast" }));
    await userEvent.click(within(await screen.findByRole("group", { name: "Reasoning" })).getByRole("button", { name: "Max" }));
    expect(screen.getByRole("button", { name: "Model: Opus 5.5 · Max · Fast" })).toBeInTheDocument();
    const worktree = screen.getByRole("button", { name: "Worktree", pressed: false });
    await userEvent.click(worktree);
    await userEvent.click(screen.getByRole("button", { name: "Run settings" }));
    await userEvent.click(await screen.findByRole("switch", { name: "Worktree", checked: true }));
    await userEvent.keyboard("{Escape}");
    expect(worktree).toHaveAttribute("aria-pressed", "false");
    await userEvent.click(worktree);
    await userEvent.type(screen.getByRole("textbox", { name: "Message" }), "Add a --json flag{Enter}");
    await waitFor(() =>
      expect(onSubmit).toHaveBeenCalledWith({
        provider: "claude",
        model: "claude-opus-5-5",
        effort: "max",
        options: { fastMode: true },
        // New threads have full access unless their project says otherwise.
        runtime_mode: "full_access",
        interaction_mode: "default",
        worktree: true,
        prompt: "Add a --json flag",
      }),
    );
    expect(h.command).not.toHaveBeenCalled();
  });
});
