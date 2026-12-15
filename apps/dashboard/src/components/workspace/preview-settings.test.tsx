import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { previewsApi, type PreviewSettings } from "@/lib/previews-api";
import { PreviewSettingsDialog } from "./preview-settings";

vi.mock("@/lib/previews-api", async (orig) => {
  const real = await orig<typeof import("@/lib/previews-api")>();
  const never = () => new Promise<never>(() => {});
  return { ...real, previewsApi: { ...real.previewsApi, putSettings: vi.fn(), bypass: vi.fn(never), hooks: vi.fn(never), maskSuggestions: vi.fn(never), suggest: vi.fn(never), flows: vi.fn(never), subsetEstimate: vi.fn(never) } };
});

const settings = {
  enabled: true,
  branches: ["*"],
  drafts: false,
  manual: false,
  paths: [],
  ignore_paths: [],
  resources: {},
  data: "branch",
  reset_every_hours: 0,
  sleep_after_s: 900,
  ttl_hours: 168,
  max_previews: 10,
  max_bytes: 0,
  max_usd_month: 0,
  secrets: { base: "development", allow_production: false },
  env: {},
  env_for: {},
  github: { comment: true, status: true, deployment: true },
  checks: { screenshot: true, logins: { admin: { page: "/login", steps: [{ type: ["#pw", "***"] }, { press: "Enter" }] } } },
  access: "link",
  feedback: true,
  note_mail: true,
  warm: true,
  seed: null,
  masking: {},
} as PreviewSettings;

/** Each service's sign-in for its flows is in the previews settings as roll answers it (a typed
 * value of its own as "***"), and saving sends `checks.logins` with it, a new service's too. */
it("saves a sign-in for another service's flows", async () => {
  vi.mocked(previewsApi.putSettings).mockResolvedValue(settings);
  render(<PreviewSettingsDialog projectId="prj_1" resources={[]} names={new Map()} settings={settings} open onClose={() => {}} onSaved={() => {}} />);
  const field = screen.getByRole("textbox", { name: "Flows' sign-ins" });
  expect(JSON.parse((field as HTMLTextAreaElement).value)).toEqual(settings.checks.logins);
  const logins = { ...settings.checks.logins, api: { page: "/session", steps: [{ type: ["#token", "$API_TOKEN"] }] } };
  fireEvent.change(field, { target: { value: JSON.stringify(logins) } });
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  expect(vi.mocked(previewsApi.putSettings).mock.calls[0][1].checks?.logins).toEqual(logins);
});
