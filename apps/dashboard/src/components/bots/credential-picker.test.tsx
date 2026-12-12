import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { BotForCredential } from "@/lib/bot-credential";
import type { OwnerBotSettings } from "@/lib/bots-api";
import { BotCredentialPicker, type PickerContext } from "./credential-picker";

const bot: BotForCredential = { handle: "rev", state: "active", personal: false, owner_user: null, credential: "inherit", endpoint_id: null, teammates: "ask_owner", provider: "claude", estop: false };
const settings = (effective_default: OwnerBotSettings["effective_default"]) =>
  ({ default_credential: "auto", default_endpoint: null, unattended: "auto", unattended_endpoint: null, asker_fallback: null, estop: false, effective_default }) as OwnerBotSettings;
const ctx = (s: OwnerBotSettings): PickerContext => ({ org: true, settings: s, pool: null, options: null, home: null, settingsHref: "/dashboard/bots/settings" });
const value = { credential: "inherit" as const, endpoint_id: null, teammates: "ask_owner" as const };

describe("what a bot runs on (docs/code/bots.md §6.1)", () => {
  it("says Auto is the model gateway once the owner runs one, and offers the gateway", () => {
    render(<BotCredentialPicker bot={bot} value={value} onChange={() => {}} ctx={ctx(settings("gateway"))} />);
    expect(screen.getByRole("radio", { name: /^Auto: the model gateway/ })).toBeChecked();
    expect(screen.getByRole("radio", { name: /^Model gateway/ })).toBeEnabled();
    expect(screen.getAllByText("Runs on the model gateway.").length).toBeGreaterThan(0);
  });

  it("can't pick the gateway where none runs", () => {
    render(<BotCredentialPicker bot={bot} value={value} onChange={() => {}} ctx={ctx(settings("asker_plan"))} />);
    expect(screen.getByRole("radio", { name: /^Auto: each asker's own plan/ })).toBeChecked();
    expect(screen.getByRole("radio", { name: /^Model gateway/ })).toBeDisabled();
  });
});
