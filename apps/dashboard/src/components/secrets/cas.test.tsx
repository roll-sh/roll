import { act, fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { Ca } from "@/lib/secrets-api";
import { Cas } from "./cas";

const CERT = "-----BEGIN CERTIFICATE-----\nMIIBintermediate\n-----END CERTIFICATE-----";
const pending = { id: "ca_2", name: "edge", certificate: "", status: "pending", intermediate: true, csr: "-----BEGIN CERTIFICATE REQUEST-----\nMIIB\n-----END CERTIFICATE REQUEST-----", unconstrained: false, generation: 1, domains: ["edge.internal"], allow_ip: false, max_days: 90, created_at: 0, created_by: "operator" } as Ca;
const api = { cas: vi.fn(async () => [pending]), installCaChain: vi.fn() };
vi.mock("./secrets-page", () => ({ useSecrets: () => ({ api }) }));

/** An intermediate made from the CLI is finished here: its signed certificate installed, which
 *  roll checks, and a refusal said with the form kept. */
it("installs a pending intermediate's signed certificate", async () => {
  render(<Cas />);
  const open = await screen.findByRole("button", { name: "Install edge's signed certificate" });
  await act(async () => void fireEvent.click(open));
  fireEvent.change(screen.getByRole("textbox", { name: "The signed certificate (PEM)" }), { target: { value: CERT } });
  api.installCaChain.mockRejectedValueOnce(new Error("it has no name constraints within edge.internal"));
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Install" })));
  expect(await screen.findByText(/no name constraints within edge.internal/)).toBeTruthy();
  api.installCaChain.mockResolvedValueOnce({ ...pending, status: "active" });
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Install" })));
  expect(api.installCaChain).toHaveBeenLastCalledWith("ca_2", { certificate: CERT, chain: undefined, unconstrained: undefined });
  expect(screen.queryByRole("button", { name: "Install" })).toBeNull();
  expect(api.cas).toHaveBeenCalledTimes(2);
});
