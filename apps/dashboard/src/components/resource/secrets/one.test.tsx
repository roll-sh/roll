import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { unfinished } from "@/lib/whose-tab";
import type { Project, Secret } from "./data";
import { One } from "./one";

const api = vi.hoisted(() => ({ value: vi.fn(async () => ({ value: "example-old", problems: [] })), versionValue: vi.fn(), totp: vi.fn(), batch: vi.fn(async () => ({ change: { seq: 3 } })) }));
vi.mock("./data", async (all) => ({
  ...(await all<typeof import("./data")>()),
  useApi: () => api,
  useRequired: () => ({}),
  useDetails: () => ({ value: { staging: { tags: [], references: ["HOST", "production.USER"], comment: "" } }, again: async () => {} }),
  useHistory: () => ({ value: [{ version: 1, seq: 1, op: "set", what: ["added"], purged: false, fp: "old", link: null, at: 1, by: "usr_2", envs: ["staging"], of: [{ env: "staging", version: 1 }], now: false }], again: async () => {} }),
}));
vi.mock("./came", () => ({ useCame: () => ({ name: () => "" }) }));
vi.mock("./who", () => ({ useWho: () => () => "iris" }));
vi.mock("./about", () => ({ Details: () => null }));
vi.mock("./approvers", async (all) => ({ ...(await all<typeof import("./approvers")>()), useWaitsFor: () => () => undefined, useWhoCould: () => () => undefined }));
vi.mock("../address", async (all) => ({ ...(await all<typeof import("../address")>()), usePageAddress: () => ({ asked: {}, go: () => {} }) }));
vi.mock("../people", () => ({ AskAdmins: () => null }));
vi.mock("@/components/secrets/people", () => ({ usePeople: () => ({ me: "usr_1" }) }));

const s = { id: "/API_KEY", key: "API_KEY", path: "/", required: false, cells: { staging: { fp: "now", version: 2, source: "own", link: null, updated_at: 1 } } } as unknown as Secret;
const staging = { slug: "staging", name: "Staging", position: 0 };

/** What somebody who may do this much can press: the buttons about its values, and what's behind "…". */
async function pressable(can: { opens?: boolean; may?: boolean }, editing?: string) {
  cleanup();
  const of = { envs: [staging], mine: can.may ? [staging] : [], secrets: [s], folders: [], found: [], bad: [], rest: [], asks: { value: [] }, opens: () => !!can.opens, may: () => !!can.may, look: () => "open", changed: () => {} } as unknown as Project;
  const rights = { change: !!can.may, contents: !!can.opens, manage: false };
  const all = { ...rights, anywhere: rights, ask: {}, in: () => ({ ...rights, ask: {} }) };
  render(<One {...({ of, project: { id: "prj_1", name: "shop", resources: [] }, can: all, s, editing, edit: () => {}, close: () => {} } as unknown as Parameters<typeof One>[0])} />);
  const buttons = screen.getAllByRole("button").map((b) => b.getAttribute("aria-label") ?? b.textContent ?? "").filter((n) => /value|older|back/i.test(n));
  fireEvent.click(screen.getByRole("button", { name: "More for this secret" }));
  return { buttons, menu: (await screen.findAllByRole("menuitem")).map((m) => m.textContent) };
}

it("shows, copies, shares and changes a value only for whoever may, and asks for none before it's pressed", async () => {
  const none = await pressable({});
  expect(none).toEqual({ buttons: [], menu: ["Copy reference"] });
  expect(screen.getByText(/You can't see its value/)).toBeTruthy();

  const reads = await pressable({ opens: true });
  expect(reads.buttons.slice(0, 2)).toEqual(["Show the value in Staging", "Copy the value in Staging"]);
  expect(reads.buttons.join()).not.toMatch(/Change/);
  expect(reads.menu).toEqual(["Copy reference", "Share by a link"]);

  const writes = await pressable({ may: true });
  expect(writes.buttons.join()).toContain("Change the value in Staging");
  expect(writes.buttons.join()).not.toMatch(/Show|Copy/);
  expect(writes.menu).not.toContain("Share by a link");

  for (const asked of Object.values(api)) expect(asked).not.toHaveBeenCalled();
});

it("says which others a value follows", async () => {
  await pressable({});
  expect(screen.getByText("Follows HOST and production.USER")).toBeTruthy();
});

it("leaving asks first while a value is typed and not saved, and not before or after", async () => {
  await pressable({ may: true }, "staging");
  const field = screen.getByLabelText<HTMLTextAreaElement>("New value in Staging");
  expect(unfinished()).toBe(false);
  fireEvent.change(field, { target: { value: "example-new" } });
  expect(unfinished()).toBe(true);
  fireEvent.click(screen.getByText("Save"));
  await waitFor(() => expect(field.value).toBe(""));
  expect(api.batch).toHaveBeenCalledOnce();
  await waitFor(() => expect(unfinished()).toBe(false));
});
