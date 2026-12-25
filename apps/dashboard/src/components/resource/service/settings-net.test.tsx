import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { appsApi, type PrivateNetwork } from "@/lib/apps-api";
import { ApiError, callQuiet } from "@/lib/roll-api";
import { Network } from "./settings-net";
import type { Settings } from "./settings-save";

vi.mock("@/lib/roll-api", async (original) => ({ ...(await original<object>()), callQuiet: vi.fn() }));
vi.mock("@/lib/secrets-api", async (original) => ({ ...(await original<object>()), secretsApi: () => ({ grid: async () => ({ rows: [] }) }) }));

const s = { service: { id: "svc_1", name: "shop" }, env: { name: "production", egress: null }, may: { deploy: true, manage: true }, desk: { project: { id: "prj_1" } }, put: vi.fn(), act: vi.fn() } as unknown as Settings;

it("keeps no pasted key of the customer's network, and sends nothing that can't work", async () => {
  vi.mocked(callQuiet).mockRejectedValue(new ApiError("no private network", 404));
  const sent = vi.spyOn(appsApi, "setPrivateNetwork").mockImplementation(async (_s, _e, body) => ({ ...body, status: "waiting for a deploy" }) as PrivateNetwork);
  render(<Network s={s} />);
  await userEvent.click(await screen.findByRole("button", { name: "Connect it" }));
  const key = screen.getByLabelText("Where its config is");
  const routes = screen.getByLabelText("What it reaches, one in each line");
  const connect = () => userEvent.click(screen.getByRole("button", { name: "Connect" }));
  const type = async (field: HTMLElement, text: string) => {
    await userEvent.clear(field);
    await userEvent.click(field);
    await userEvent.paste(text);
  };

  // The config itself.
  await type(key, "[Interface]\nPrivateKey = aaaa");
  expect(key).toHaveValue("");
  screen.getByText(/config itself, so it wasn't kept/);
  await type(routes, "db.acme.corp=10.0.3.4:5432");
  await connect();
  await screen.findByText(/Point at a secret of Production/);
  // Another environment's.
  await type(key, "roll://staging/WG");
  await connect();
  await screen.findByText(/Point at a secret of Production/);
  // A name without a dot, one as WireGuard's target, this machine itself, and one port twice.
  await type(key, "roll://production/WG");
  for (const [line, no] of [["db=10.0.3.4:5432", /DNS name/], ["api.acme.corp=api.internal.acme:443", /not a name/], ["lo.acme.corp=127.0.0.1:80", /not a loopback/], ["db.acme.corp=10.0.3.4:5432\nreplica.acme.corp=10.0.3.5:5432", /two routes go to port 5432/]] as const) {
    await type(routes, line);
    await connect();
    await screen.findByText(no);
  }
  expect(sent).not.toHaveBeenCalled();

  await type(routes, "DB.acme.corp=10.0.3.4:5432\ncache.acme.corp=[fd00::1]:6379");
  await connect();
  await waitFor(() => expect(sent).toHaveBeenCalledTimes(1));
  expect(sent).toHaveBeenCalledWith("svc_1", "production", {
    kind: "wireguard",
    secret: "roll://production/WG",
    routes: [
      { name: "db.acme.corp", target: "10.0.3.4:5432" },
      { name: "cache.acme.corp", target: "[fd00::1]:6379" },
    ],
  });
});
