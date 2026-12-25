import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useRef, useState } from "react";
import { expect, it } from "vitest";
import { Beside } from "../resource/beside";
import { AddButton, Line, Lines } from "../resource/settings";
import { useFocusRescue } from "./focus-rescue";

const button = (name: string) => screen.getByRole("button", { name });

it("goes on to the next line when one is taken away with the keyboard, after a question too", async () => {
  function Page() {
    const page = useRef<HTMLDivElement>(null);
    useFocusRescue(page);
    const [all, set] = useState(["api", "web", "worker"]);
    const [asked, ask] = useState<string>();
    const drop = (name: string) => set((all) => all.filter((n) => n !== name));
    return (
      <>
        <div ref={page}>
          <Lines>
            {all.map((n) => (
              <Line key={n} label={"Take off " + n} remove={() => (n === "web" ? drop(n) : ask(n))}>
                {n}
              </Line>
            ))}
          </Lines>
          <AddButton onClick={() => {}}>Add one</AddButton>
        </div>
        {asked && (
          <div role="dialog">
            {/* The line goes at once, and the question has its way out, a longer one on a busy computer. */}
            <button autoFocus onClick={() => (drop(asked), setTimeout(ask, asked === "api" ? 100 : 500, undefined))}>
              Delete it
            </button>
          </div>
        )}
      </>
    );
  }
  render(<Page />);
  const user = userEvent.setup();
  const asked = async (name: string) => {
    button("Take off " + name).focus();
    await user.keyboard("{Enter}");
    expect(button("Delete it")).toHaveFocus();
    await user.keyboard("{Enter}");
  };
  await asked("api");
  await waitFor(() => expect(button("Take off web")).toHaveFocus());
  await user.keyboard("{Enter}");
  await waitFor(() => expect(button("Take off worker")).toHaveFocus());
  await asked("worker");
  await waitFor(() => expect(button("Add one")).toHaveFocus());
});

it("gives a button the focus back that was off while it worked", async () => {
  let done = () => {};
  function Page() {
    const page = useRef<HTMLDivElement>(null);
    useFocusRescue(page);
    const [busy, set] = useState(false);
    done = () => set(false);
    return (
      <div ref={page}>
        <button>Before</button>
        <button disabled={busy} onClick={(e) => (e.currentTarget.blur(), set(true))}>
          Restore
        </button>
      </div>
    );
  }
  render(<Page />);
  const user = userEvent.setup();
  button("Restore").focus();
  await user.keyboard("{Enter}");
  expect(button("Restore")).toBeDisabled();
  expect(document.body).toHaveFocus();
  act(() => done());
  await waitFor(() => expect(button("Restore")).toHaveFocus());
});

it("gives the focus back to what opened a panel, and to the place where that's gone with it", async () => {
  function Page() {
    const page = useRef<HTMLDivElement>(null);
    useFocusRescue(page);
    const [rows, set] = useState(["one", "two"]);
    const [open, show] = useState<string>();
    return (
      <div ref={page}>
        <div>
          <button>Find</button>
          {rows.map((r) => (
            <button key={r} onClick={() => show(r)}>
              {r}
            </button>
          ))}
        </div>
        {open && (
          <Beside key={open} title={open} close={() => setTimeout(show)}>
            {/* As an address and an answer do it: not within the press. */}
            <button onClick={() => setTimeout(() => (set(rows.filter((r) => r !== open)), show(undefined)))}>Delete it</button>
          </Beside>
        )}
      </div>
    );
  }
  render(<Page />);
  const user = userEvent.setup();
  button("two").focus();
  await user.keyboard("{Enter}");
  button("Close").focus();
  await user.keyboard("{Enter}");
  await waitFor(() => expect(button("two")).toHaveFocus());
  await user.keyboard("{Enter}");
  button("Delete it").focus();
  await user.keyboard("{Enter}");
  await waitFor(() => expect(screen.queryByRole("button", { name: "two" })).toBeNull());
  await waitFor(() => expect(button("Find")).toHaveFocus());
});
