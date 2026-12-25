import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import type { Jump } from "@/lib/jump";

// The code of ⌘K comes when the test says so, as on a slow line; what it names comes later still.
const gate = vi.hoisted(() => {
  let open = () => {};
  const code = new Promise<void>((r) => (open = r));
  return { code, open: () => open(), known: { now: false, tell: () => {} } };
});
const went = vi.hoisted(() => vi.fn());
vi.mock("./palette-ask", async () => {
  await gate.code;
  const { useReducer } = await import("react");
  const { AskPanel } = await import("./ask");
  type Props = Pick<Parameters<typeof AskPanel>[0], "typed" | "onHere"> & { onClose: () => void };
  const places = [{ id: "env", label: "New environment", hint: "" }, { id: "net", label: "Networking", hint: "" }] as unknown as Jump[];
  return {
    PaletteAsk: ({ onClose, typed, onHere }: Props) => {
      gate.known.tell = useReducer((n: number) => n + 1, 0)[1];
      return (
        <AskPanel
          autoFocus
          typed={typed}
          onHere={onHere}
          settled={() => gate.known.now}
          jumps={(q) => (gate.known.now ? places : []).filter((p) => p.label.toLowerCase().includes(q))}
          onJump={(j) => (onClose(), went(j.id))}
          onAsk={(q) => went(`asked: ${q}`)}
        />
      );
    },
  };
});

const { PaletteHost } = await import("./palette");
const { MarkStateProvider } = await import("./mark-state");

it("⌘K takes every key from the first press on, and Enter waits for what was typed", async () => {
  render(
    <MarkStateProvider>
      <button>Before</button>
      <PaletteHost />
    </MarkStateProvider>,
  );
  screen.getByRole("button", { name: "Before" }).focus();
  await userEvent.keyboard("{Meta>}k{/Meta}new e");
  expect(screen.getByLabelText("Go to or ask")).toHaveValue("new e");
  expect(screen.queryByRole("dialog")).toBeNull();

  // Its code comes in the middle of a word: the dialog's field goes on where the first one was.
  await act(async () => gate.open());
  const box = await screen.findByRole("combobox", { name: "Go to or ask" });
  await waitFor(() => expect(screen.getAllByLabelText("Go to or ask")).toHaveLength(1));
  expect(box).toHaveFocus();
  await userEvent.keyboard("nv{Enter}");
  expect(box).toHaveValue("new env");
  expect(went).not.toHaveBeenCalled();
  expect(screen.getByRole("status")).toHaveTextContent("One moment");

  gate.known.now = true;
  act(() => gate.known.tell());
  expect(went.mock.calls).toEqual([["env"]]);
  await waitFor(() => expect(screen.getByRole("button", { name: "Before" })).toHaveFocus());
});
