import { readFileSync } from "node:fs";
import { createRef } from "react";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { appsApi } from "@/lib/apps-api";
import { Look, Looking } from "@/lib/known";
import type { Desk } from "./desk";
import { Variables } from "./variables";

vi.mock("./var-side", () => ({ Side: () => null }));
vi.mock("@/lib/roll-api", async (original) => ({
  ...(await original<object>()),
  callQuiet: vi.fn(async (path: string) =>
    path.endsWith("/environments")
      ? [{ name: "production" }]
      : path.endsWith("/variables")
        ? { vars: [{ name: "API_KEY", masked: "••••", source: "service" }, { name: "TOKEN", masked: "", source: "service", sealed: true }] }
        : [],
  ),
}));

const read = vi.spyOn(appsApi, "reveal");
beforeEach(() => {
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  read.mockReset().mockResolvedValue({ API_KEY: "sk_live_1" });
});

const app = { id: "svc_1", name: "production", service: { value: { name: "shop", environments: [{ name: "production" }] } }, deploys: {}, events: {}, again: async () => {} };
const show = (contents: boolean) => {
  const look = new Look(true);
  const desk = { app, main: "production", asked: {}, go: () => {}, project: { id: "prj_1", resources: [] }, can: { in: () => ({ change: true, contents }) } } as unknown as Desk;
  render(
    <Looking value={look}>
      <Variables desk={desk} find={createRef()} />
    </Looking>,
  );
  return look;
};
const more = async () => fireEvent.click(await screen.findByRole("button", { name: "More for all of them" }));
const all = async () => {
  await more();
  fireEvent.click(await screen.findByRole("menuitem", { name: "Show all in Production" }));
};

it("shows every value by a press, until the page is left", async () => {
  const look = show(true);
  await screen.findByText("API_KEY");
  expect(read).not.toHaveBeenCalled();
  await all();
  await screen.findByText("sk_live_1");
  expect(read).toHaveBeenCalledExactlyOnceWith("svc_1", "production");
  await act(async () => (look.set(false), look.set(true)));
  expect(screen.queryByText("sk_live_1")).toBeNull();

  // An answer that comes after they left isn't there when they're back.
  let answer = (_: Record<string, string>) => {};
  read.mockReturnValue(new Promise((done) => (answer = done)));
  await all();
  await act(async () => (look.set(false), look.set(true)));
  await act(async () => answer({ API_KEY: "sk_live_1" }));
  expect(screen.queryByText("sk_live_1")).toBeNull();
});

it("offers no values to who may not read them", async () => {
  show(false);
  await more();
  await screen.findByRole("menuitem", { name: "Paste a .env" });
  expect(screen.queryByRole("menuitem", { name: /^(Show all|Copy Production)/ })).toBeNull();
});

it("keeps Add on a phone, also with the styles of Secrets on the page", async () => {
  const phone = document.createElement("style");
  phone.textContent = readFileSync("src/components/resource/secrets/secrets.css", "utf8").replaceAll("@container rb (max-width: 820px)", "@media screen");
  document.head.append(phone);
  show(true);
  await screen.findByRole("button", { name: "Add" });
  phone.remove();
});
