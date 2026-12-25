import { useState } from "react";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { appsApi, type Variables } from "@/lib/apps-api";
import { Add, NONE, type New } from "./var-add";
import type { Vars } from "./vars";

const sent = vi.spyOn(appsApi, "setVariables");
beforeEach(() => void sent.mockReset().mockResolvedValue({ vars: [] } as unknown as Variables));

const column = (slug: string, name: string) => ({ slug, name, env: { name: slug }, rights: { deploy: true } });
const of = {
  id: "svc_1",
  service: "shop",
  columns: [column("staging", "Staging"), column("production", "Production")],
  vars: [{ name: "OLD_KEY", from: "own", cells: { staging: { name: "OLD_KEY", masked: "••••", source: "service" }, production: null } }],
  desk: { app: { id: "svc_1", name: "production" }, asked: {} },
  changed: async () => {},
  hear: () => {},
} as unknown as Vars;
function Page({ start }: { start?: Partial<New> }) {
  const [now, set] = useState<New>({ ...NONE, ...start });
  return <Add of={of} now={now} set={set} close={() => {}} />;
}
const type = (label: string, value: string) => fireEvent.change(screen.getByLabelText(label), { target: { value } });
const save = () => fireEvent.click(screen.getByRole("button", { name: /^(Save|Replace it)/ }));

it("seals a new variable with a secret's name unless somebody says otherwise, and what they said stays", async () => {
  render(<Page />);
  type("Name", "MODE");
  expect(screen.getByLabelText(/^Seal it for good/)).not.toBeChecked();
  type("Name", "STRIPE_SECRET_KEY");
  type("Value", "sk_live_1");
  expect(screen.getByLabelText(/shop runs with it, and nobody can read it again/)).toBeChecked();
  save();
  await waitFor(() => expect(sent).toHaveBeenLastCalledWith("svc_1", "production", { set: { STRIPE_SECRET_KEY: "sk_live_1" }, seal: ["STRIPE_SECRET_KEY"] }));

  // The next one: said once by hand, its name can change without changing that.
  await waitFor(() => expect(screen.getByLabelText("Name")).toHaveValue(""));
  type("Name", "MAPS_KEY");
  fireEvent.click(screen.getByLabelText(/^Seal it for good/));
  type("Name", "PUBLIC_MAPS_KEY");
  type("Value", "pk_1");
  expect(screen.getByLabelText(/^Seal it for good/)).not.toBeChecked();
  save();
  await waitFor(() => expect(sent).toHaveBeenLastCalledWith("svc_1", "production", { set: { PUBLIC_MAPS_KEY: "pk_1" } }));
});

it("seals a pasted .env's secrets, says how many, and leaves the ones that are there as they are", async () => {
  render(<Page start={{ text: "MODE=prod\nAPI_TOKEN=a\nDB_PASSWORD=b\nPUBLIC_KEY=c\nOLD_KEY=d", into: ["staging", "production"], turned: ["OLD_KEY"] }} />);
  expect(screen.getByLabelText(/^Seal 4 of them for good where it's new/)).toBeChecked();
  fireEvent.click(screen.getByRole("button", { name: "Seal PUBLIC_KEY" }));
  expect(screen.getByLabelText(/^Seal 3 of them/)).toBeChecked();
  save();
  await waitFor(() => expect(sent).toHaveBeenCalledTimes(2));
  const set = { MODE: "prod", API_TOKEN: "a", DB_PASSWORD: "b", PUBLIC_KEY: "c", OLD_KEY: "d" };
  expect(sent).toHaveBeenNthCalledWith(1, "svc_1", "staging", { set, seal: ["API_TOKEN", "DB_PASSWORD"] });
  expect(sent).toHaveBeenNthCalledWith(2, "svc_1", "production", { set, seal: ["API_TOKEN", "DB_PASSWORD", "OLD_KEY"] });
});

it("seals none of a pasted .env once the tick is off", async () => {
  render(<Page start={{ text: "API_TOKEN=a\nMODE=prod" }} />);
  fireEvent.click(screen.getByLabelText(/^Seal API_TOKEN for good/));
  save();
  await waitFor(() => expect(sent).toHaveBeenCalledWith("svc_1", "production", { set: { API_TOKEN: "a", MODE: "prod" } }));
});
