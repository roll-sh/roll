import { fireEvent, render, screen } from "@testing-library/react";
import type { ReactNode } from "react";
import { describe, expect, it, vi } from "vitest";
import type { Deployment, Environment, OpenAlert, Service } from "@/lib/apps-api";
import { MarkStateProvider } from "../mark-state";
import { ServicePage } from "./service-page";

const T0 = 1_760_000_000_000;

const service: Service = {
  id: "svc_1",
  project: "prj_1",
  name: "web",
  source: { kind: "image", image: "nginx:1.27" },
  build: { builder: "auto" },
  run: { type: "web", port: 80, min_instances: 0, max_instances: 1, concurrency: 50, cpu: 0.25, memory_mb: 512, health_timeout_s: 60, suspend_after_s: 30, sleep_after_s: 900 },
  registry: null,
  git_login: null,
  github: null,
  created_at: T0,
  environments: [{ name: "production", state: "running", url: "https://web.roll.test", active: { id: "dep_1", revision: null, created_at: T0 }, latest: { id: "dep_1", status: "active" }, needs_deploy: false, ephemeral: false }],
};

const env: Environment = {
  ...service.environments[0],
  service: "svc_1",
  branch: null,
  ephemeral: false,
  instances: [],
  domains: [],
  port: null,
  needs_deploy: false,
  private: false,
  next_run_at: null,
  crash_loop: null,
  created_at: T0,
};

const deploy: Deployment = {
  id: "dep_1",
  service: "svc_1",
  environment: "production",
  status: "active",
  trigger: "api",
  revision: null,
  message: "First deploy",
  image: "nginx:1.27",
  plan: null,
  error: null,
} as Deployment;

const later = <T,>() => new Promise<T>(() => {});

// What the next read of deployments does: the real list, or a failure.
const reads = vi.hoisted(() => ({ deploys: async (): Promise<unknown> => [], alerts: async (): Promise<unknown> => [], acked: [] as string[], env: null as unknown, put: [] as unknown[][] }));

vi.mock("@/lib/apps-api", async (orig) => {
  const real = await orig<typeof import("@/lib/apps-api")>();
  const fake = new Proxy({} as typeof real.appsApi, {
    get: (_, key) =>
      ({
        service: async () => service,
        environment: async () => reads.env ?? env,
        putEnvironment: async (...a: unknown[]) => {
          reads.put.push(a);
          return reads.env ?? env;
        },
        deploys: () => reads.deploys(),
        alerts: () => reads.alerts(),
        ackAlert: async ({ id }: { id: string }) => {
          reads.acked.push(id);
          return {};
        },
      })[key as string] ?? (() => later()),
  });
  return { ...real, appsApi: fake, followChanges: () => () => {} };
});
const nav = vi.hoisted(() => vi.fn());
vi.mock("@tanstack/react-router", () => ({ useNavigate: () => nav }));
vi.mock("@/components/link", () => ({ Link: ({ href, children, className }: { href: string; children: ReactNode; className?: string }) => <a href={href} className={className}>{children}</a> }));
vi.mock("../app-shell", () => ({
  AppShell: ({ crumb, actions, children }: { crumb: ReactNode; actions?: ReactNode; children: ReactNode }) => (
    <div>
      <nav>{crumb}</nav>
      {actions}
      <main>{children}</main>
    </div>
  ),
}));
vi.mock("@/lib/workspace-store", () => ({
  useWorkspace: () => ({ status: "ready", projects: [], inventory: new Map(), kinds: new Set(), spend: new Map(), staged: {} }),
  workspace: { refresh: vi.fn() },
}));

describe("ServicePage", () => {
  // The page renders "Connecting" first and the service once it loads: every hook has to run on
  // both renders (a hook after an early return throws React's #310 on the second).
  it("loads a service and shows its environment and deployments", async () => {
    reads.deploys = async () => [deploy];
    render(
      <MarkStateProvider>
        <ServicePage id="svc_1" />
      </MarkStateProvider>,
    );
    expect(await screen.findByText("First deploy")).toBeInTheDocument();
    expect(screen.getAllByText("web").length).toBeGreaterThan(0);
  });

  // A deploy started from the header or the banner shows how it's going on any tab (Vercel's and
  // Railway's), its build log a click away; the "Redeploy to apply" banner waits meanwhile.
  it("shows a deploy on its way from another tab and opens its build log", async () => {
    reads.deploys = async () => [{ ...deploy, id: "dep_2", status: "building", message: "Fix the cart", revision: "8c1f2ab9d", created_at: Date.now(), started_at: Date.now() }, deploy];
    render(
      <MarkStateProvider>
        <ServicePage id="svc_1" tab="variables" />
      </MarkStateProvider>,
    );
    fireEvent.click(await screen.findByRole("button", { name: "View the build log" }));
    expect(screen.getByText("8c1f2ab").parentElement!.textContent).toMatch(/started just now/);
    expect(nav).toHaveBeenLastCalledWith(expect.objectContaining({ href: expect.stringMatching(/\/dashboard\/apps\/svc_1(\?|$)/) }));
    expect(nav.mock.lastCall![0].href).not.toContain("tab=");
  });

  // A failed read is a failure with a Retry, never "nothing deployed".
  it("says a failed read of deployments and reads them again on Retry", async () => {
    reads.deploys = async () => {
      throw new Error("rolld answered 500");
    };
    render(
      <MarkStateProvider>
        <ServicePage id="svc_1" />
      </MarkStateProvider>,
    );
    expect(await screen.findByText(/Couldn't load deployments: rolld answered 500/)).toBeInTheDocument();
    expect(screen.queryByText(/Nothing deployed/)).not.toBeInTheDocument();
    reads.deploys = async () => [deploy];
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByText("First deploy")).toBeInTheDocument();
    expect(screen.queryByText(/Couldn't load deployments/)).not.toBeInTheDocument();
  });

  // An alert firing on the service shows on its page, not only in the project's Notifications,
  // and is acknowledged there; another service's or environment's isn't shown.
  it("shows the service's open alert and acknowledges it", async () => {
    reads.deploys = async () => [deploy];
    const open: OpenAlert = { id: "alr_1", seq: 1, kind: "alert.log", service: "svc_1", environment: "production", about: 'web in production: its log says "timeout"', opened_at: Date.now(), acked: null, escalated_at: null };
    reads.alerts = async () => [open, { ...open, id: "alr_2", service: "svc_2", about: "api in production: its 5xx rate is 9%" }];
    render(
      <MarkStateProvider>
        <ServicePage id="svc_1" />
      </MarkStateProvider>,
    );
    expect(await screen.findByText(/Alert: its log says "timeout"/)).toBeInTheDocument();
    expect(screen.queryByText(/5xx rate/)).not.toBeInTheDocument();
    reads.alerts = async () => [{ ...open, acked: { by: "ada", at: Date.now() } }];
    fireEvent.click(screen.getByRole("button", { name: "Acknowledge" }));
    expect(await screen.findByText(/acknowledged by ada/)).toBeInTheDocument();
    expect(reads.acked).toEqual(["alr_1"]);
    expect(screen.queryByRole("button", { name: "Acknowledge" })).not.toBeInTheDocument();
  });

  // An environment made before its own data was the default shares production's database: one
  // quiet line says so, and its action gives it a branch (review 34, product gap 1).
  it("says an environment shares production's database and gives it its own data", async () => {
    reads.deploys = async () => [deploy];
    reads.alerts = async () => [];
    reads.env = { ...env, name: "staging", shares_production_data: true };
    render(
      <MarkStateProvider>
        <ServicePage id="svc_1" env="staging" />
      </MarkStateProvider>,
    );
    expect(await screen.findByText(/Shares production's database/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Give it its own data" }));
    expect(reads.put).toEqual([["svc_1", "staging", { data: "branch" }]]);
    reads.env = null;
  });
});
