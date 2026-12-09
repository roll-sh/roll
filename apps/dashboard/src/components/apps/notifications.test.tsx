import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { NotifyTarget } from "@/lib/apps-api";
import { MarkStateProvider } from "../mark-state";
import { NotificationsPanel } from "./notifications";
import { useRunner } from "./shared";

const target: NotifyTarget = { id: "nt_1", project: "prj_1", kind: "webhook", host: "hooks.example.com", events: ["deploy.failed", "alert.errors"], environments: [], services: [], previews: false, created_at: 0 };

const answers = vi.hoisted(() => ({ test: async (): Promise<unknown> => ({ ok: true, code: 200, error: null }) }));

vi.mock("@/lib/apps-api", async (orig) => {
  const real = await orig<typeof import("@/lib/apps-api")>();
  const fake = new Proxy({} as typeof real.appsApi, {
    get: (_, key) =>
      ({
        notifyTargets: async () => [target],
        services: async () => [],
        alerts: async () => [],
        testNotifyTarget: () => answers.test(),
      })[key as string] ?? (() => new Promise(() => {})),
  });
  return { ...real, appsApi: fake };
});

function Panel() {
  const runner = useRunner(() => {});
  return <NotificationsPanel project="prj_1" projectName="shop" runner={runner} />;
}

/** A target's Test says what it got back beside the target (a test isn't one of its deliveries,
 *  so nothing else would): sent, or why it didn't arrive. */
it("says whether a target's test arrived", async () => {
  render(
    <MarkStateProvider>
      <Panel />
    </MarkStateProvider>,
  );
  fireEvent.click(await screen.findByRole("button", { name: "Test" }));
  expect(await screen.findByRole("status")).toHaveTextContent("Test sent: it answered 200.");
  answers.test = async () => ({ ok: false, code: 500, error: "answered 500: busy" });
  fireEvent.click(screen.getByRole("button", { name: "Test" }));
  expect(await screen.findByText("The test didn't arrive: it answered 500.")).toBeInTheDocument();
});
