import { describe, expect, it } from "vitest";
import type { Link, ProjectImport, Service } from "@/lib/apps-api";
import { planImport, sealedFor, stepLine, variablesFor } from "./import-run";

const svc = (name: string, source: Service["source"], run: Partial<Service["run"]> = {}): Service =>
  ({ id: `svc_${name}`, project: "prj_a", name, source, build: { builder: "auto" }, run: { type: "web", min_instances: 0, max_instances: 3, concurrency: 50, cpu: 0.5, memory_mb: 512, ...run }, registry: null, created_at: 1, environments: [] }) as unknown as Service;

describe("importing a project's file", () => {
  it("plans as roll up --all does: what's there is matched by name, only what differs changes, another source stops it", () => {
    const imp: ProjectImport = {
      roll_toml: "",
      notes: [],
      databases: { db: { kind: "postgres" }, cache: { kind: "redis" } },
      apps: {
        web: { source: { kind: "image", image: "ghcr.io/acme/web:2" }, branch: null, run: { port: 3000, min_instances: 1 }, links: [{ kind: "postgres", name: "db" }], variables: {}, generate: [], ask: [] },
        jobs: { source: { kind: "upload", root: "jobs" }, branch: null, run: { type: "worker" }, links: [{ kind: "redis", name: "cache" }], variables: { MODE: "x" }, generate: [], ask: [] },
        api: { source: { kind: "repo", repo: "acme/api", root: null }, branch: "main", run: {}, links: [], variables: {}, generate: [], ask: [] },
      },
    };
    const linked: Link[] = [{ kind: "postgres", ref: "pg_1" } as Link];
    const have = {
      services: new Map([
        ["web", { service: svc("web", { kind: "image", image: "ghcr.io/acme/web:1" }, { port: 3000 }), links: linked }],
        ["api", { service: svc("api", { kind: "image", image: "x" }), links: [] }],
      ]),
      dbs: new Map([["postgres:db", "pg_1"]]),
    };
    expect(planImport(imp, have).map((s) => { const l = stepLine(s); return `${l.mark} ${l.text}`; })).toEqual([
      "= postgres database db",
      "+ redis database cache",
      "= service web (image ghcr.io/acme/web:1)",
      "~ settings web (min_instances)",
      "↑ deploy web",
      "+ service jobs (from jobs): roll up --all uploads its code",
      "~ link jobs to cache",
      "! api is already here and runs an image. Rename it in the file, or leave it out",
    ]);
    // A new service's variables: what's made for it, and what reads as a secret, is sealed from
    // the start; a reference isn't.
    const app = { source: { kind: "image" as const, image: "x" }, branch: null, run: {}, links: [], variables: { NODE_ENV: "production" }, generate: ["SESSION_SECRET"], ask: [{ name: "STRIPE_KEY", ask: "Your Stripe key", default: null }, { name: "REGION", ask: "Where", default: "eu" }] };
    const vars = variablesFor(app, { STRIPE_KEY: "sk_test_1" }, () => "made");
    expect(vars).toEqual({ NODE_ENV: "production", SESSION_SECRET: "made", STRIPE_KEY: "sk_test_1", REGION: "eu" });
    expect(sealedFor(app, { ...vars, API_TOKEN: "${{ api.TOKEN }}" })).toEqual(["SESSION_SECRET", "STRIPE_KEY"]);
  });

  it("lets an app write in a bucket the import makes for it, and only read in one that's here", () => {
    const app = (name: string) => ({ source: { kind: "image" as const, image: "x" }, branch: null, run: {}, links: [{ kind: "bucket" as const, name }], variables: {}, generate: [], ask: [] });
    const imp = (access?: "read" | "write"): ProjectImport => ({ roll_toml: "", notes: [], databases: { made: { kind: "bucket", access }, here: { kind: "bucket", access } }, apps: { one: app("made"), two: app("here") } });
    const said = (i: ProjectImport, newBucket?: "read" | "write") =>
      planImport(i, { services: new Map(), dbs: new Map([["bucket:here", "here"]]), newBucket }).flatMap((s) => (s.op === "link" ? [stepLine(s).text] : []));
    expect(said(imp(), "write")).toEqual(["link one to made (reads, adds and deletes files)", "link two to here (reads files)"]);
    expect(said(imp(), "read")).toEqual(["link one to made (reads files)", "link two to here (reads files)"]);
    // Who may not let it write reads who can, about the one made for it alone.
    const notes = (i: ProjectImport, newBucket?: "read" | "write") => planImport(i, { services: new Map(), dbs: new Map([["bucket:here", "here"]]), newBucket }).filter((s) => s.op === "note").map((s) => stepLine(s).text);
    expect(notes(imp(), "read")).toEqual(["one: only reads files in made. An admin of this project can let it add and delete them"]);
    expect([notes(imp(), "write"), notes(imp("read"), "read"), notes(imp())]).toEqual([[], [], []]);
    expect(said(imp("read"), "write")).toEqual(["link one to made (reads files)", "link two to here (reads files)"]);
    // Where the server doesn't ask what an app may do, it isn't told.
    expect(said(imp())).toEqual(["link one to made", "link two to here"]);
  });

  it("says that a running app is without a bucket the file lets it only read", () => {
    const imp = (access?: "read" | "write"): ProjectImport => ({ roll_toml: "", notes: [], databases: { files: { kind: "bucket", access } }, apps: { web: { source: { kind: "image", image: "x" }, branch: null, run: {}, links: [{ kind: "bucket", name: "files" }], variables: {}, generate: [], ask: [] } } });
    const plan = (i: ProjectImport, access?: "read" | "write", active: object | null = { id: "dep_1" }) => {
      const service = { ...svc("web", { kind: "image", image: "x" }), environments: [{ name: "production", active, latest: null, ephemeral: false }] } as unknown as Service;
      return planImport(i, { services: new Map([["web", { service, links: [{ kind: "bucket", ref: "files", access } as Link] }]]), dbs: new Map([["bucket:files", "files"]]) }).slice(2).map((s) => stepLine(s).text);
    };
    expect(plan(imp("read"), "write")).toEqual(["link web to files (reads files)", "web: the running app is without the bucket files until its next deploy"]);
    expect(plan(imp("read"), "write", null)).toEqual(["link web to files (reads files)"]);
    // Nothing changes, more is given, the file doesn't say, or the server doesn't keep the two apart.
    expect([plan(imp("read"), "read"), plan(imp("write"), "read"), plan(imp(), "write"), plan(imp("read"))]).toEqual([[], ["link web to files (reads, adds and deletes files)"], [], []]);
  });
});
