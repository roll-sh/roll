import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import type { Lasting } from "@/lib/secrets-api";
import { noteRevealAsk } from "@/lib/reveal-ask";
import { AskFirst } from "./ask-first";
import type { Project } from "./data";

const ask = vi.hoisted(() => vi.fn(async () => ({ id: "rr_1" })));
const address = vi.hoisted(() => ({ asked: {} as Record<string, string>, go: vi.fn() }));
vi.mock("./data", async (all) => ({ ...(await all<typeof import("./data")>()), useApi: () => ({ openRevealRequest: ask }) }));
vi.mock("../address", async (all) => ({ ...(await all<typeof import("../address")>()), usePageAddress: () => address }));
beforeEach(() => (ask.mockClear(), (address.asked = {})));

const of = { envs: [{ slug: "production", name: "Production" }], changed: () => {} } as unknown as Project;
const say = async () => {
  fireEvent.change(await screen.findByLabelText("Why you need it"), { target: { value: "the nightly job" } });
  fireEvent.click(screen.getByRole("button", { name: "Ask" }));
};

it("a sync that waits for somebody's yes is asked for as it was refused", async () => {
  const lasting = { registration: "sync", name: "vercel", environment: "production", paths: ["/"], to: "vercel shop" } as Lasting;
  render(<AskFirst of={of} project="prj_1" />);
  // Another project's isn't this page's to ask for.
  act(() => noteRevealAsk(403, "/v1/secrets/projects/prj_2/syncs", { code: "lasting_approval_required", lasting, project: "prj_2" }));
  expect(screen.queryByRole("dialog")).toBeNull();
  act(() => noteRevealAsk(403, "/v1/secrets/projects/prj_1/syncs", { code: "lasting_approval_required", lasting, project: "prj_1" }));
  expect(await screen.findByText("vercel shop")).toBeTruthy();
  await say();
  await waitFor(() => expect(ask).toHaveBeenCalledWith("production", { kind: "lasting", lasting, reason: "the nightly job" }));
});

it("several values are asked for at once, so one yes is enough for all of them", async () => {
  address.asked = { see: "production:/payments:STRIPE_KEY,OTHER" };
  render(<AskFirst of={of} project="prj_1" />);
  expect(await screen.findByText("Ask to see 2 secrets in Production?")).toBeTruthy();
  await say();
  await waitFor(() => expect(ask).toHaveBeenCalledWith("production", { path: "/payments", keys: ["STRIPE_KEY", "OTHER"], reason: "the nightly job" }));
});
