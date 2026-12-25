import { act, fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi, type Mock } from "vitest";
import type { Environment, SecretsApi } from "@/lib/secrets-api";
import type { Secret } from "@roll/secrets/types";
import { EnvView } from "./env-view";
import { Reveal } from "./ui";

/** A stand-in for `secretsApi`: answers a test gives, and loads nobody answers stay pending. */
const answers = new Map<string, Mock>();
const api = new Proxy({} as SecretsApi, {
  get(_, key) {
    if (typeof key !== "string") return undefined;
    let fn = answers.get(key);
    if (!fn) answers.set(key, (fn = vi.fn(() => new Promise(() => {}))));
    return fn;
  },
});
const fn = (key: keyof SecretsApi) => api[key] as unknown as Mock;

const ctx = { project: { id: "prj_1", name: "shop" }, api, envs: [] as Environment[], standard: [] as Environment[], previews: [], reloadEnvs: vi.fn(), historyDays: null, validityChecks: "off" as const, search: {}, go: vi.fn(), resourceName: () => "", required: [], serious: 0, reloadRequired: vi.fn(), personal: true };
vi.mock("./secrets-page", () => ({ useSecrets: () => ctx, secretsHref: () => "/" }));

const env: Environment = { id: "env_staging", slug: "staging", name: "Staging", position: 0, kind: "standard", base: null, labels: {}, expires_at: null, protected: false, approvals: 0, approvers: [], created_at: 0, secrets: 1, max_age_days: null, notify: null, trusted: false, approval_ttl_days: 7, step_up: false, reveal_approval: false, unused_after_days: 30 };
const secret: Secret = { id: "sec_1", key: "DATABASE_URL", path: "/", type: "shared", version: 3, comment: "", tags: [], link: null, fp: "f1", references: [], updated_at: 0, updated_by: "ann", source: { kind: "own" }, overridden: false, expires_at: null };

beforeEach(() => {
  answers.clear();
  fn("secrets").mockResolvedValue([secret]);
  fn("requests").mockResolvedValue([]);
  fn("imports").mockResolvedValue([]);
  fn("insights").mockResolvedValue({ path: "/", max_age_days: null, reads_since: 0, keys: [] });
});

describe("a revealed secret, to a screen reader", () => {
  it("is text the toggle points at, not hidden behind its label, and a copy is said", async () => {
    Object.assign(navigator, { clipboard: { writeText: vi.fn(async () => {}), readText: vi.fn(async () => "") } });
    render(<Reveal load={async () => ({ value: "s3cret", problems: [] })} />);
    await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Reveal the value" })));
    const hide = screen.getByRole("button", { name: "Hide the value" });
    expect(hide).toHaveAccessibleDescription("s3cret");
    expect(hide).not.toContainElement(screen.getByText("s3cret"));
    await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Copy the value" })));
    expect(screen.getByRole("status")).toHaveTextContent("Copied, cleared from the clipboard in 90 seconds");
  });
});

describe("a folder's actions", () => {
  it("are offered only as far as the caller's access goes", async () => {
    // A viewer: names and versions, no values, no writes.
    fn("folders").mockResolvedValue({ path: "/", folders: [], can: ["read"] });
    render(<EnvView env={env} />);
    await screen.findByText("DATABASE_URL");
    await screen.findByText(/Your access here doesn't include revealing values/);
    for (const name of ["Reveal the value", "Copy the value", "Edit DATABASE_URL", "Add", /Paste \.env/, /Link a resource/, /Export/]) expect(screen.queryByRole("button", { name })).toBeNull();
    await act(async () => void fireEvent.click(screen.getByRole("button", { name: "More for DATABASE_URL" })));
    expect(screen.queryByRole("menuitem", { name: /Delete/ })).toBeNull();
    expect(screen.queryByRole("menuitem", { name: /Share once/ })).toBeNull();
    expect(screen.getByRole("menuitem", { name: /Copy reference/ })).toBeInTheDocument();
  });

  it("judge what's the project's by the project, for a caller with rights on one folder", async () => {
    // An admin of this folder alone: its own actions, but no decoy and no "who can read it".
    fn("folders").mockResolvedValue({ path: "/", folders: [], can: ["read", "reveal", "write", "delete", "admin"], can_environment: ["read"], can_project: ["read"] });
    render(<EnvView env={env} />);
    await screen.findByText("DATABASE_URL");
    expect(screen.getByRole("button", { name: /Link a resource/ })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "More for this folder" })).toBeNull();
    await act(async () => void fireEvent.click(screen.getByRole("button", { name: "More for DATABASE_URL" })));
    expect(screen.getByRole("menuitem", { name: /Delete/ })).toBeInTheDocument();
    expect(screen.queryByRole("menuitem", { name: /Who can read it/ })).toBeNull();
  });
});

it("the question before a rotation starts on Keep, and a held Enter doesn't answer it", async () => {
  fn("folders").mockResolvedValue({ path: "/", folders: [], can: ["read", "write"] });
  fn("secrets").mockResolvedValue([{ ...secret, link: { kind: "redis", ref: "cache", field: "url", mode: "managed", options: {} } }]);
  render(<EnvView env={env} />);
  await screen.findByText("DATABASE_URL");
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "More for DATABASE_URL" })));
  await act(async () => void fireEvent.click(screen.getByRole("menuitem", { name: /Rotate/ })));
  expect(screen.getByRole("button", { name: "Keep" })).toHaveFocus();
  // Stopped before the browser presses the button.
  expect(fireEvent.keyDown(screen.getByRole("button", { name: "Rotate" }), { key: "Enter", repeat: true })).toBe(false);
  expect(fn("rotate")).not.toHaveBeenCalled();
});

describe("a folder", () => {
  it("is deleted from the environment's menu once its name is typed, and the view goes up a level", async () => {
    ctx.search = { path: "/payments" };
    try {
      fn("folders").mockResolvedValue({ path: "/payments", folders: [], can: ["read", "write", "delete"], can_environment: ["read"], can_project: ["read"] });
      fn("deleteFolder").mockResolvedValue({ change: null });
      const typed = vi.spyOn(window, "prompt").mockReturnValue("payments");
      render(<EnvView env={env} />);
      await screen.findByText("DATABASE_URL");
      await act(async () => void fireEvent.click(screen.getByRole("button", { name: "More for this folder" })));
      await act(async () => void fireEvent.click(screen.getByRole("menuitem", { name: /Delete this folder/ })));
      // It holds a key: its name is asked for first.
      expect(typed).toHaveBeenCalledWith(expect.stringContaining("Type payments to confirm"));
      expect(fn("deleteFolder")).toHaveBeenCalledWith("staging", "/payments");
      expect(ctx.go).toHaveBeenLastCalledWith({ env: "staging", path: undefined });
    } finally {
      ctx.search = {};
    }
  });
});
