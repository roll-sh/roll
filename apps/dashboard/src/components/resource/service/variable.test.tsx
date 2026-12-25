import { useState } from "react";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { ConfirmHost } from "@/components/confirm-dialog";
import { appsApi, type Variables } from "@/lib/apps-api";
import { SecretsError } from "@/lib/secrets-call";
import { useNotice } from "@/lib/notice";
import { Side } from "./var-side";
import { OneVar, type Draft } from "./variable";
import type { Vars } from "./vars";

const secrets = vi.hoisted(() => ({ set: vi.fn() }));
vi.mock("../people", () => ({ AskAdmins: () => null }));
vi.mock("@/lib/roll-api", async (original) => ({ ...(await original<object>()), callQuiet: vi.fn(async () => []) }));
vi.mock("@/lib/secrets-api", async (original) => ({ ...(await original<object>()), secretsApi: () => secrets }));

const sent = vi.spyOn(appsApi, "setVariables");
const opened = vi.spyOn(appsApi, "reveal");
beforeEach(() => {
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  secrets.set.mockReset().mockResolvedValue({});
  sent.mockReset().mockResolvedValue({ vars: [] } as unknown as Variables);
  opened.mockReset().mockResolvedValue({ API_KEY: "sk_live_1" });
});

const column = (slug: string, name: string) => ({ slug, name, env: { name: slug }, rights: { deploy: true, values: true }, store: { available: true, state: "apps" } });
const own = { name: "API_KEY", masked: "••••", source: "service" };
/** API_KEY as the variables' place has it, with what each environment has under it. */
const of = (cells: Record<string, object | null>, links: object[] = []) =>
  ({
    id: "svc_1",
    service: "shop",
    columns: Object.keys(cells).map((slug) => column(slug, slug.replace(/^./, (c) => c.toUpperCase()))),
    vars: [{ name: "API_KEY", from: "own", cells }],
    links: { value: links },
    differ: {},
    pending: {},
    desk: { app: { id: "svc_1", name: "production", service: { value: { environments: [] } }, events: {}, deploys: {} }, project: { id: "prj_1", name: "shop", resources: [] }, rights: { service: true }, can: { manage: true }, asked: {}, open: vi.fn(), go: vi.fn(), who: () => ({}) },
    changed: async () => {},
    hear: () => {},
  }) as unknown as Vars;
function Page({ of, at }: { of: Vars; at?: string }) {
  const [all, set] = useState<Record<string, Draft>>({});
  const drafts = { all, set: (key: string, d: Draft | null) => set((was) => Object.fromEntries(Object.entries({ ...was, [key]: d }).filter(([, x]) => x)) as Record<string, Draft>) };
  return (
    <>
      <OneVar of={of} v={of.vars[0]} drafts={drafts} editing={at} edit={() => {}} close={() => {}} />
      <ConfirmHost />
      <output>{useNotice()?.text}</output>
    </>
  );
}
const move = async () => {
  fireEvent.click(screen.getByRole("button", { name: "More for this variable" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Keep it in Secrets" }));
  fireEvent.click(await screen.findByRole("button", { name: "Move it" }));
};

it("has a value in Secrets before the variable points at it", async () => {
  render(<Page of={of({ production: own })} />);
  await move();
  await waitFor(() => expect(sent).toHaveBeenCalledTimes(1));
  expect(secrets.set).toHaveBeenCalledWith("production", "API_KEY", { value: "sk_live_1", message: "moved from shop" }, "/services/svc_1");
  expect(secrets.set.mock.invocationCallOrder[0]).toBeLessThan(sent.mock.invocationCallOrder[0]);
  expect(sent).toHaveBeenCalledWith("svc_1", "production", { set: { API_KEY: "roll://production/services/svc_1/API_KEY" } });
});

it("leaves a variable as it is when Secrets asks somebody first", async () => {
  secrets.set.mockRejectedValue(new SecretsError("needs approval", 409, "approval_required"));
  render(<Page of={of({ production: own })} />);
  await move();
  await screen.findByText(/wait for somebody's yes\. Add it in Secrets first/);
  expect(sent).not.toHaveBeenCalled();
});

it("has nothing to open a sealed variable with", () => {
  const { rerender } = render(<Page of={of({ production: own })} />);
  screen.getByRole("button", { name: "Show the value in Production" });
  screen.getByRole("button", { name: "Copy the value in Production" });
  rerender(<Page of={of({ production: { ...own, masked: "", sealed: true } })} />);
  screen.getByText("Sealed");
  expect(screen.queryByRole("button", { name: /^(Show|Copy) the value/ })).toBeNull();
  expect(opened).not.toHaveBeenCalled();
});

it("seals a secret's value where it's new, unless somebody says otherwise, and never one that was open", async () => {
  render(<Page of={of({ staging: null, production: own })} at="staging" />);
  const type = () => fireEvent.change(screen.getByLabelText("New value in Staging"), { target: { value: "sk_test_1" } });
  type();
  expect(screen.getByLabelText(/^Seal it for good/)).toBeChecked();
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(sent).toHaveBeenLastCalledWith("svc_1", "staging", { set: { API_KEY: "sk_test_1" }, seal: ["API_KEY"] }));
  type();
  fireEvent.click(screen.getByLabelText(/^Seal it for good/));
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(sent).toHaveBeenLastCalledWith("svc_1", "staging", { set: { API_KEY: "sk_test_1" } }));
});

it("makes a link's new login only once somebody said yes", async () => {
  const rotate = vi.spyOn(appsApi, "rotateLink").mockResolvedValue({ deployments: [], waiting: [] } as never);
  render(
    <>
      <Side of={of({ production: own }, [{ kind: "postgres", ref: "prj_9", name: "main-db", vars: ["DATABASE_URL"], rotates: true }])} pick={() => {}} />
      <ConfirmHost />
    </>,
  );
  fireEvent.click(screen.getByRole("button", { name: "More for main-db" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Make a new login" }));
  const yes = await screen.findByRole("button", { name: "Make a new one" });
  expect(rotate).not.toHaveBeenCalled();
  fireEvent.click(yes);
  await waitFor(() => expect(rotate).toHaveBeenCalledWith("svc_1", "postgres", "prj_9"));
});
