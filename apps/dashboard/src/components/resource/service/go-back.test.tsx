import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { appsApi, type DataRollbackPlan } from "@/lib/apps-api";
import type { Deploy } from "./data";
import type { Hand } from "./desk";
import { GoBack } from "./go-back";

const dep = (id: string, status: string) => ({ id, status, trigger: "push", created_at: Date.now(), message: "Prices", actor: "usr_1" }) as unknown as Deploy;

it("goes back only once somebody says so, and takes the databases along only when that's ticked", async () => {
  vi.spyOn(appsApi, "rollbackPlan").mockResolvedValue({ ready: true, databases: [{ kind: "postgres", ref: "prj_1", at: 1_766_000_000, allowed: true }] } as unknown as DataRollbackPlan);
  const act = { back: vi.fn(async () => {}), backWithData: vi.fn(async () => {}) };
  const to = dep("dep_1", "superseded");
  const desk = {
    app: { id: "svc_1", name: "production", acting: null, service: { value: { links: [{ kind: "postgres", ref: "prj_1" }], source: { kind: "git" } } }, env: { value: { active: { id: "dep_2" }, run: {} } }, deploys: { value: [dep("dep_2", "active"), to] }, events: { value: [] } },
    act,
    who: () => ({ name: "maya" }),
    rights: { manage: true },
  } as unknown as Hand;
  render(<GoBack desk={desk} to={to} />);
  const ask = () => fireEvent.click(screen.getByRole("button", { name: "Roll back" }));
  const yes = (name: string) => fireEvent.click(screen.getAllByRole("button", { name }).at(-1)!);

  ask();
  const data = await screen.findByLabelText("The data too");
  // Enter pressed twice only opens it.
  await vi.waitFor(() => expect(screen.getByRole("dialog")).toHaveFocus());
  expect(data).not.toBeChecked();
  expect(act.back).not.toHaveBeenCalled();
  yes("Roll back");
  expect(act.back).toHaveBeenCalledWith("back:dep_1", to, false);
  expect(act.backWithData).not.toHaveBeenCalled();

  ask();
  fireEvent.click(await screen.findByLabelText("The data too"));
  await screen.findByText(/is gone from the app until you put it back/);
  yes("Roll back with the data");
  expect(act.backWithData).toHaveBeenCalledWith(to, false);
  expect(act.back).toHaveBeenCalledTimes(1);
});
