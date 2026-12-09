import { render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { ApiError } from "@/lib/roll-api";
import { MarkStateProvider } from "../mark-state";
import { ProjectApps } from "./project-apps";

// What rolld's gate answers a signed-in person who isn't roll's admin, on every apps route here.
const refused = () => Promise.reject(new ApiError("this API is for roll's admins for now", 403, "operator_only"));
const api = vi.hoisted(() => ({ services: vi.fn(), drains: vi.fn(), limits: vi.fn(), projectUsage: vi.fn() }));
vi.mock("@/lib/apps-api", async (orig) => ({ ...(await orig<typeof import("@/lib/apps-api")>()), appsApi: api }));
vi.mock("@/lib/workspace-store", () => ({ useWorkspace: () => ({ inventory: new Map() }) }));
// Their own notifications answer them (…/notifications/me): the panel stays.
vi.mock("./notifications", () => ({ NotificationsPanel: () => <section>Notifications</section> }));

describe("ProjectApps", () => {
  it("shows a member who isn't roll's admin one quiet line, not the forms they're refused", async () => {
    for (const fn of Object.values(api)) fn.mockImplementation(refused);
    render(
      <MarkStateProvider>
        <ProjectApps project="prj_1" projectName="shop" />
      </MarkStateProvider>,
    );
    expect(await screen.findByText(/Only roll's admins manage shop's services for now/)).toBeInTheDocument();
    expect(screen.getByText("Notifications")).toBeInTheDocument();
    expect(screen.queryByText("Log drains")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /^Add/ })).not.toBeInTheDocument();
    expect(screen.queryByText(/couldn't be read/)).not.toBeInTheDocument();
  });
});
