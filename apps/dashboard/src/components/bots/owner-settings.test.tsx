import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it } from "vitest";
import type { BotOptions, OwnerBotSettings } from "@/lib/bots-api";
import { HowBotsPay } from "./owner-settings";

const settings = { default_credential: "auto", default_endpoint: null, unattended: "auto", unattended_endpoint: null, asker_fallback: null, personal_bots: true, personal_work: false, second_person: true, agents_per_turn: 2, estop: true, estop_by: "maya", estop_at: null, digest_hour: 9, tz: "UTC", effective_default: "asker_plan", updated_by: null, updated_at: null } as OwnerBotSettings;
const page = (admin: boolean, more: Partial<OwnerBotSettings> = {}, options: BotOptions | null = null) => render(<HowBotsPay owner="acme" org admin={admin} settings={{ ...settings, ...more }} pool={null} options={options} onSaved={() => {}} />);
const row = (name: string) => screen.getByText(name).closest("div")?.textContent;

it("shows a member what an org's bots run on in words, with nothing to press that only an admin may", () => {
  page(false);
  for (const role of ["radio", "switch", "combobox"]) expect(screen.queryAllByRole(role)).toEqual([]);
  expect(screen.queryByRole("button", { name: "Turn bots back on" })).toBeNull();
  const stands = (name: string) => screen.getByText(name).nextElementSibling?.textContent;
  expect([stands("Members' own bots"), stands("Members' own work"), stands("A second person"), stands("Someone with no plan")]).toEqual(["Yes", "No", "Yes", "Offered nothing"]);
  // What only reads opens for them too.
  fireEvent.click(screen.getByRole("button", { name: /^What it comes to/ }));
  expect(screen.getByRole("button", { name: /^What it comes to/ })).toHaveAttribute("aria-expanded", "true");
});

it("tells a member when the pool or the key bots are set to is gone", () => {
  page(false, { default_credential: "pool", unattended: "endpoint", unattended_endpoint: "ep_old" }, { homes: [], endpoints: [], repos: [], manage: false });
  expect(row("What bots run on")).toContain("This org has no pool yet. An admin can make one in Pool.");
  expect(row("When no one asked")).toContain("A key that was deleted");
});

it("lets an admin change them", () => {
  page(true);
  fireEvent.click(screen.getByRole("button", { name: /^Rules/ }));
  fireEvent.click(screen.getByRole("switch", { name: "Members' own work" }));
  expect(screen.getByRole("button", { name: "Save" })).toBeEnabled();
  expect(screen.getByRole("button", { name: "Turn bots back on" })).toBeEnabled();
});
