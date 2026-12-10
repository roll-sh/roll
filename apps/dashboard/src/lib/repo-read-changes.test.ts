import { expect, it } from "vitest";
import type { Change, ChangeState, CodeApi } from "./code-api";
import { CHANGES_PAGE, readChanges } from "./repo-read";

const change = (number: number, state: ChangeState) => ({ id: `chg_${number}`, number, state }) as unknown as Change;

/** Open asks for every state that's still in flight, so an open pull request older than the newest
 *  200 of every state is in it; a tab that reaches a page says it shows the newest. */
it("asks the server for each tab's states", async () => {
  const asked: (ChangeState | undefined)[] = [];
  const all: Change[] = [change(250, "open"), change(3, "conflict"), ...Array.from({ length: CHANGES_PAGE }, (_, i) => change(1000 + i, "landed"))];
  const code = {
    changes: async (_repo: string, state?: ChangeState) => {
      asked.push(state);
      return all.filter((c) => !state || c.state === state).slice(0, CHANGES_PAGE);
    },
  } as unknown as CodeApi;
  const open = await readChanges(code, "acme/web", "open");
  expect(asked).toEqual(["open", "queued", "conflict"]);
  expect(open.changes.map((c) => c.number)).toEqual([250, 3]);
  expect(open.capped).toBe(false);
  expect((await readChanges(code, "acme/web", "landed")).capped).toBe(true);
});
