import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import type { Enterprise, EnterpriseIdp } from "@/lib/access-api";
import { ApiError } from "@/lib/roll-api";
import { EnterprisePanel } from "./enterprise";

const idp = (name: string): EnterpriseIdp => ({ issuer: `https://${name}.example`, name, domains: ["acme.test"] });
const enterprise = vi.fn();
const setIdps = vi.fn();
vi.mock("@/lib/access-api", async (orig) => ({
  ...(await orig<typeof import("@/lib/access-api")>()),
  accessApi: { enterprise: () => enterprise(), setIdps: (idps: EnterpriseIdp[], version?: string) => setIdps(idps, version), catalog: async () => ({ products: [], presets: [] }) },
}));
vi.mock("@/lib/accounts-api", async (orig) => ({ ...(await orig<typeof import("@/lib/accounts-api")>()), accountsApi: { ssoConnections: async () => [] } }));

const as = (version: string, ...idps: EnterpriseIdp[]): Enterprise => ({ idps, version, apps: [], audience: "https://api.example", token_endpoint: "" });
const trust = async (name: string) => {
  await userEvent.click(await screen.findByRole("button", { name: "Trust a provider" }));
  await userEvent.type(screen.getByLabelText("Issuer"), `https://${name}.example`);
  await userEvent.type(screen.getByLabelText("Email domains it vouches for"), "acme.test{Enter}");
};

/** The trusted providers are saved as one list, which somebody else may have changed since the page opened. */
beforeEach(() => {
  enterprise.mockReset();
  setIdps.mockReset().mockImplementation(async (idps: EnterpriseIdp[]) => ({ idps, version: "saved" }));
});

it("trusting a provider keeps out one that somebody stopped trusting since", async () => {
  enterprise.mockResolvedValueOnce(as("v1", idp("left"), idp("okta")));
  enterprise.mockResolvedValueOnce(as("v2", idp("left"), idp("okta"))).mockResolvedValue(as("v3", idp("okta")));
  // It moves once more between the read and the save.
  setIdps.mockRejectedValueOnce(new ApiError("changed", 409, "moved"));
  render(<EnterprisePanel />);
  await trust("entra");
  await waitFor(() => expect(setIdps).toHaveBeenCalledTimes(2));
  expect(setIdps.mock.calls[1]).toEqual([[idp("okta"), expect.objectContaining({ issuer: "https://entra.example" })], "v3"]);
  await waitFor(() => expect(screen.queryByText("https://left.example")).toBeNull());
});

it("never replaces a provider the page didn't show", async () => {
  enterprise.mockResolvedValueOnce(as("v1")).mockResolvedValue(as("v2", { ...idp("okta"), admins: true }));
  render(<EnterprisePanel />);
  await trust("okta");
  expect(await screen.findByText(/Somebody changed this provider since you opened this page/)).toBeInTheDocument();
  expect(await screen.findByText("signs in admins")).toBeInTheDocument();
  expect(setIdps).not.toHaveBeenCalled();
});

it("stops trusting one provider and keeps one that was added since", async () => {
  vi.spyOn(window, "confirm").mockReturnValue(true);
  enterprise.mockResolvedValueOnce(as("v1", idp("okta"))).mockResolvedValue(as("v2", idp("okta"), idp("entra")));
  render(<EnterprisePanel />);
  const row = (await screen.findByText("https://okta.example")).closest("li")!;
  await userEvent.click(within(row).getByRole("button", { name: "Stop trusting" }));
  await waitFor(() => expect(setIdps).toHaveBeenCalledExactlyOnceWith([idp("entra")], "v2"));
});
