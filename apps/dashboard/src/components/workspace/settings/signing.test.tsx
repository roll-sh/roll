import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { appsApi } from "@/lib/apps-api";
import { forgetKnown } from "@/lib/known";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { useKept } from "../../resource/settings";
import { Signing } from "./signing";

const pem = (letter: string) => `-----BEGIN PUBLIC KEY-----\n${letter.repeat(64)}\n${letter.repeat(20)}==\n-----END PUBLIC KEY-----`;
const rule = vi.hoisted(() => ({ now: { keys: [] as string[], required: false, roll_key: "" } }));
vi.mock("@/lib/roll-api", async (orig) => ({ ...(await orig<typeof import("@/lib/roll-api")>()), call: async () => rule.now }));
vi.mock("@/lib/apps-api", async (orig) => {
  const real = await orig<typeof import("@/lib/apps-api")>();
  return { ...real, appsApi: { ...real.appsApi, signing: vi.fn(async () => rule.now), setSigning: vi.fn(), deleteSigning: vi.fn() } };
});

function Section() {
  return <Signing project={{ id: "prj", name: "shop", resources: [] } as unknown as WorkspaceProject} may kept={useKept()} />;
}
beforeEach(() => {
  forgetKnown();
  vi.clearAllMocks();
  rule.now = { keys: [], required: false, roll_key: pem("R") };
});

it("lets only signed images deploy once there's a key, sent as cosign wrote it", async () => {
  render(<Section />);
  fireEvent.click(await screen.findByRole("radio", { name: "Only signed ones" }));
  const field = await screen.findByPlaceholderText("-----BEGIN PUBLIC KEY-----");
  expect(appsApi.setSigning).not.toHaveBeenCalled();
  fireEvent.input(field, { target: { value: "ssh-ed25519 AAAA" } });
  fireEvent.submit(field);
  expect(await screen.findByText(/That's no public key/)).toBeTruthy();
  // A field takes the lines away.
  fireEvent.input(field, { target: { value: pem("A").replace(/\n/g, " ") } });
  fireEvent.submit(field);
  await waitFor(() => expect(appsApi.setSigning).toHaveBeenCalledWith("prj", { keys: [pem("A")], required: true }));
});

it("keeps a key somebody else added meanwhile, and ends the rule with the last one", async () => {
  rule.now = { ...rule.now, keys: [pem("A")], required: true };
  const { unmount } = render(<Section />);
  const out = await screen.findByRole("button", { name: "Take key 1 out" });
  rule.now = { ...rule.now, keys: [pem("A"), pem("B")] };
  fireEvent.click(out);
  await waitFor(() => expect(appsApi.setSigning).toHaveBeenCalledWith("prj", { keys: [pem("B")], required: true }));
  unmount();
  forgetKnown();
  rule.now = { ...rule.now, keys: [pem("B")] };
  render(<Section />);
  fireEvent.click(await screen.findByRole("button", { name: "Take key 1 out" }));
  await waitFor(() => expect(appsApi.deleteSigning).toHaveBeenCalledWith("prj"));
});
