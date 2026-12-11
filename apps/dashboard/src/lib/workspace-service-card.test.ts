import { expect, it } from "vitest";
import type { Service } from "./apps-api";
import { service } from "./workspace-resources";

const svc = (env: Partial<Service["environments"][number]>): Service =>
  ({
    id: "svc_1",
    name: "web",
    source: { kind: "image", image: "nginx:1.27" },
    run: { type: "web", min_instances: 0, max_instances: 1, cpu: 0.25, memory_mb: 512 },
    environments: [{ name: "production", state: "running", url: null, active: { id: "dep_1", revision: null, created_at: 1 }, latest: { id: "dep_1", status: "active" }, needs_deploy: false, ephemeral: false, ...env }],
  }) as unknown as Service;

/** A service's newest deploy that failed reads so on its card (Railway's), whether nothing serves
 *  or an older deployment keeps serving; a healthy one says nothing of it. */
it("says a failed deploy on the card, first or while an older one serves", () => {
  expect(service(svc({})).deployFailed).toBeUndefined();
  const first = service(svc({ active: null, state: "none", latest: { id: "dep_1", status: "failed" } }));
  expect([first.state, first.stateLabel, first.deployFailed]).toEqual(["failed", "Deploy failed", "first"]);
  const live = service(svc({ latest: { id: "dep_2", status: "failed" } }));
  expect(live.stateLabel).toMatch(/· last deploy failed$/);
  expect(live.deployFailed).toBe("live");
  // The API's own flag says it too, whatever the latest row reads.
  expect(service(svc({ attention: ["deploy_failed"] })).deployFailed).toBe("live");
});
