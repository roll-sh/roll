import { Trash2 } from "lucide-react";
import { useReducedMotion } from "@roll/brand";
import { shown } from "@/lib/shown";
import { confirmAction } from "../confirm-dialog";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { appsApi, SERVICE_NAME, type Build, type Environment, type MetricAlert, type RouteAlert, type RouteSlo, type Prices, type PushState, type Reset, type Run, type Service, type ServicePatch, type Source } from "@/lib/apps-api";
import { Field, Segmented } from "../redis/shared";
import { btn, Confirm, danger, input, LoadError, Panel, panel, primary } from "../ui";
import { Link } from "@/components/link";
import { ActivityPanel } from "./activity";
import { TransferOffer } from "./transfers";
import { DuplicatePanel } from "./duplicate";
import { EnvironmentPanel, InstancesPanel } from "./environment";
import { resourceKey } from "@/lib/workspace-resources";
import { useWorkspace } from "@/lib/workspace-store";
import { CPU, MEMORY, mb, message, since, type Runner } from "./shared";
import { SidecarsPanel } from "./sidecars";
import { ChecksPanel } from "./checks";
import { HeartbeatsPanel } from "./heartbeats";
import { PrivateNetworkPanel } from "./private-network";
import { SplitPanel } from "./split";
import { Silences } from "./silences";
import { OutboundIpsSetting } from "./outbound-ips";
import { useDraft, useLeaveGuard } from "@/lib/drafts";


/** The queues a worker can follow in a roll Redis, as `run.scale` names them. */
const REDIS_QUEUE_KINDS = ["sidekiq", "bullmq", "celery", "list"] as const;
type RedisQueueKind = (typeof REDIS_QUEUE_KINDS)[number];
const REDIS_QUEUE_HINTS: Record<RedisQueueKind, string> = {
  sidekiq: "the length of queue:<name>",
  bullmq: "the length of bull:<name>:wait",
  celery: "the length of the queue's list",
  list: "the length of a list",
};

/** The form's values, as text (empty: the default). */
interface Form {
  name: string;
  sourceKind: Source["kind"];
  repo: string;
  /** A Git source's URL. */
  url: string;
  root: string;
  image: string;
  builder: Build["builder"];
  dockerfile: string;
  /** A buildpacks build's builder image and the image the app runs on. */
  builderImage: string;
  runImage: string;
  /** The Dockerfile's stage to build. */
  target: string;
  install: string;
  build: string;
  output: string;
  buildStart: string;
  /** Watch paths, comma-separated. */
  watch: string;
  /** System packages, comma- or space-separated. */
  packages: string;
  /** The build's timeout, minutes. */
  buildTimeout: string;
  buildSize: string;
  submodules: boolean;
  /** Private roll code repos submodules may come from, comma-separated. */
  submoduleRepos: string;
  lfs: boolean;
  otel: boolean;
  type: Run["type"];
  port: string;
  start: string;
  preDeploy: string;
  /** Once in a preview after its first deploy goes live (`run.preview_seed`). */
  previewSeed: string;
  /** Once before a preview is deleted (`run.teardown`). */
  teardown: string;
  /** The service of the project this one goes live after (`run.release_after`). */
  releaseAfter: string;
  schedule: string;
  timezone: string;
  timeout: string;
  retries: string;
  min: string;
  floors: string;
  max: string;
  concurrency: string;
  queue: string;
  cpu: number;
  memory: number;
  healthPath: string;
  healthTimeout: string;
  healthEvery: string;
  healthFailures: string;
  healthCommand: string;
  drain: string;
  cpuTarget: string;
  busyCpu: string;
  latencyTarget: string;
  /** run.oidc_audiences, comma-separated. */
  oidcAudiences: string;
  memoryTarget: string;
  alertMemory: string;
  alertErrors: string;
  alertP95: string;
  sloObjective: string;
  sloRoutes: string;
  metricsPath: string;
  /** `name: pattern`, one a line. */
  logMetrics: string;
  metricsPort: string;
  sloLatency: string;
  sloWindow: string;
  alertCapacity: string;
  alertLog: string;
  alertLogCount: string;
  /** CPU alert, a share of each instance's cpu. */
  alertCpu: string;
  /** Alerts on its own gauges, one a line (`queue_depth > 100 for 5m`). */
  alertMetrics: string;
  alertRoutes: string;
  alertAnomaly: boolean;
  rolloutSteps: string;
  rolloutStep: string;
  rolloutErrors: string;
  rolloutManual: boolean;
  rolloutChecks: boolean;
  /** The new instances start beside the old ones (false: the old ones stop first). */
  rolloutOverlap: boolean;
  h2c: boolean;
  /** With h2c: a gRPC health check, the service's name (empty: the server); off when unchecked. */
  healthGrpc: boolean;
  healthGrpcService: string;
  public: boolean;
  restart: "always" | "on_failure" | "never";
  restartTries: string;
  /** Hours between each instance's replacement (6–168); empty: never. */
  restartEvery: string;
  affinity: boolean;
  tcp: boolean;
  udp: boolean;
  rollbackOnCrash: boolean;
  rebuildOnBase: boolean;
  skewProtection: boolean;
  blockOn: "" | "critical" | "high" | "medium" | "low";
  scaleStream: string;
  scaleGroup: string;
  scaleVhost: string;
  scaleQueue: string;
  /** A Redis on the project the worker follows a queue in, which kind of queue, its key or name. */
  scaleRedis: string;
  scaleRedisKind: RedisQueueKind;
  scaleRedisName: string;
  /** Sidekiq's scheduled and retried jobs whose time has come count too. */
  scaleDue: boolean;
  scaleMetric: string;
  scalePer: string;
  /** The first of `run.push` (the rest are kept as they are). */
  pushStream: string;
  pushTopic: string;
  pushGroup: string;
  pushPath: string;
  pushDead: string;
  /** "oidc": each POST carries roll's OIDC token; "": the environment's CRON_SECRET. */
  pushAuth: string;
  suspendAfter: string;
  sleepAfter: string;
  volumeMount: string;
  volumeSize: string;
  volumeShared: boolean;
  /** Hours between scheduled backups ("" the default, a day; 0 by hand only). */
  backupEvery: string;
  /** Backups kept ("" the default, seven). */
  backupKeep: string;
}

const str = (v: string | number | undefined | null) => (v == null ? "" : String(v));

/** The form after the service changed under it (a panel beside it saved, or someone else did):
 *  `next` (the service as it is now) wherever the person hasn't edited `form` since `base`. */
export function rebase(form: Form, base: Form, next: Form): Form {
  const out = { ...next };
  for (const k of Object.keys(form) as (keyof Form)[]) {
    if (form[k] !== base[k]) (out as Record<keyof Form, unknown>)[k] = form[k];
  }
  return out;
}

export function formOf(s: Service): Form {
  return {
    name: s.name,
    sourceKind: s.source.kind,
    repo: s.source.kind === "repo" ? s.source.repo : "",
    url: s.source.kind === "git" ? s.source.url : "",
    root: s.source.kind === "repo" || s.source.kind === "git" ? str(s.source.root) : "",
    image: s.source.kind === "image" ? s.source.image : "",
    builder: s.build.builder,
    dockerfile: str(s.build.dockerfile),
    builderImage: str(s.build.builder_image),
    runImage: str(s.build.run_image),
    target: str(s.build.target),
    install: str(s.build.install),
    build: str(s.build.build),
    output: s.build.output ?? "",
    buildStart: str(s.build.start),
    watch: (s.build.watch ?? []).join(", "),
    packages: (s.build.packages ?? []).join(" "),
    buildTimeout: s.build.timeout_s ? String(Math.round(s.build.timeout_s / 60)) : "",
    buildSize: s.build.size ?? "small",
    submodules: !!s.build.submodules,
    submoduleRepos: (s.build.submodule_repos ?? []).join(", "),
    lfs: !!s.build.lfs,
    otel: !!s.build.otel,
    type: s.run.type,
    port: str(s.run.port),
    start: str(s.run.start),
    preDeploy: str(s.run.pre_deploy),
    previewSeed: str(s.run.preview_seed),
    teardown: str(s.run.teardown),
    releaseAfter: str(s.run.release_after),
    schedule: str(s.run.schedule),
    timezone: str(s.run.timezone),
    timeout: str(s.run.timeout_s),
    retries: str(s.run.retries),
    min: str(s.run.min_instances),
    floors: (s.run.schedule_scale ?? []).flatMap(floorLines).join("\n"),
    max: str(s.run.max_instances),
    concurrency: str(s.run.concurrency),
    queue: str(s.run.queue_s),
    cpu: s.run.cpu,
    memory: s.run.memory_mb,
    healthPath: str(s.run.health_path),
    healthTimeout: str(s.run.health_timeout_s),
    healthEvery: str(s.run.health_every_s),
    healthFailures: str(s.run.health_failures),
    healthCommand: str(s.run.health_command),
    drain: str(s.run.drain_s),
    cpuTarget: str(s.run.cpu_target),
    busyCpu: str(s.run.busy_cpu),
    latencyTarget: str(s.run.latency_target_ms),
    oidcAudiences: (s.run.oidc_audiences ?? []).join(", "),
    memoryTarget: str(s.run.memory_target),
    alertMemory: str(s.run.alerts?.memory_pct),
    alertErrors: str(s.run.alerts?.error_pct),
    alertP95: str(s.run.alerts?.p95_ms),
    sloObjective: str(s.run.slo?.objective),
    sloRoutes: (s.run.slo?.routes ?? []).map(routeSloLine).join("\n"),
    metricsPath: s.run.metrics ? (s.run.metrics.path ?? "/metrics") : "",
    logMetrics: (s.run.log_metrics ?? []).map((m) => `${m.name}: ${m.pattern}`).join("\n"),
    metricsPort: str(s.run.metrics?.port),
    sloLatency: str(s.run.slo?.latency_ms),
    sloWindow: str(s.run.slo?.window_days),
    alertCapacity: str(s.run.alerts?.capacity_pct),
    alertLog: s.run.alerts?.log_match ?? "",
    alertLogCount: str(s.run.alerts?.log_count ?? 10),
    alertCpu: str(s.run.alerts?.cpu_pct ?? 0),
    alertMetrics: (s.run.alerts?.metrics ?? []).map(metricAlertLine).join("\n"),
    alertRoutes: (s.run.alerts?.routes ?? []).map(routeAlertLine).join("\n"),
    alertAnomaly: !!s.run.alerts?.anomaly,
    rolloutSteps: (s.run.rollout?.steps ?? []).join(", "),
    rolloutStep: str(s.run.rollout?.step_s),
    rolloutErrors: str(s.run.rollout?.error_pct),
    rolloutManual: !!s.run.rollout?.manual,
    rolloutChecks: !!s.run.rollout?.checks,
    rolloutOverlap: s.run.rollout?.overlap !== false,
    h2c: !!s.run.h2c,
    healthGrpc: s.run.health_grpc != null,
    healthGrpcService: s.run.health_grpc ?? "",
    public: s.run.public !== false,
    restart: s.run.restart ?? "always",
    restartTries: str(s.run.restart_tries),
    restartEvery: str(s.run.restart_every_h),
    affinity: !!s.run.affinity,
    tcp: !!s.run.tcp,
    udp: !!s.run.udp,
    rollbackOnCrash: !!s.run.rollback_on_crash,
    rebuildOnBase: !!s.run.rebuild_on_base,
    skewProtection: !!s.run.skew_protection,
    blockOn: s.run.block_on ?? "",
    scaleStream: s.run.scale?.stream ?? "",
    scaleGroup: s.run.scale?.group ?? "",
    scaleVhost: s.run.scale?.vhost ?? "",
    scaleQueue: s.run.scale?.queue ?? "",
    scaleRedis: s.run.scale?.redis ?? "",
    scaleRedisKind: REDIS_QUEUE_KINDS.find((k) => s.run.scale?.[k]) ?? "sidekiq",
    scaleRedisName: REDIS_QUEUE_KINDS.map((k) => s.run.scale?.[k]).find(Boolean) ?? "",
    scaleDue: !!s.run.scale?.due,
    scaleMetric: s.run.scale?.metric ?? "",
    scalePer: str(s.run.scale?.per_instance),
    pushStream: s.run.push?.[0]?.stream ?? "",
    pushTopic: s.run.push?.[0]?.topic ?? "",
    pushGroup: s.run.push?.[0]?.group ?? "",
    pushPath: s.run.push?.[0]?.path ?? "",
    pushDead: s.run.push?.[0]?.dead_letter ?? "",
    pushAuth: s.run.push?.[0]?.auth ?? "",
    suspendAfter: str(s.run.suspend_after_s),
    sleepAfter: str(s.run.sleep_after_s),
    volumeMount: s.run.volume?.mount ?? "",
    volumeSize: str(s.run.volume?.size_gb),
    volumeShared: !!s.run.volume?.shared,
    backupEvery: str(s.run.volume?.backups?.every_hours),
    backupKeep: str(s.run.volume?.backups?.keep),
  };
}

/** What changed between the service and the form, as a PATCH body (a cleared field is `null`: its default). */
export function patchOf(s: Service, f: Form): ServicePatch {
  const before = formOf(s);
  const patch: ServicePatch = {};
  const text = (v: string) => (v.trim() ? v.trim() : null);
  const num = (v: string) => (v.trim() ? Number(v) : null);
  if (f.name !== before.name) patch.name = f.name;
  if (f.sourceKind !== before.sourceKind || f.repo !== before.repo || f.url !== before.url || f.root !== before.root || f.image !== before.image)
    patch.source =
      f.sourceKind === "repo"
        ? { kind: "repo", repo: f.repo.trim(), ...(f.root.trim() ? { root: f.root.trim() } : {}) }
        : f.sourceKind === "git"
          ? { kind: "git", url: f.url.trim(), ...(f.root.trim() ? { root: f.root.trim() } : {}) }
          : f.sourceKind === "image"
            ? { kind: "image", image: f.image.trim() }
            : { kind: "upload" };
  const build: Reset<Build> = {};
  if (f.builder !== before.builder) build.builder = f.builder;
  if (f.dockerfile !== before.dockerfile) build.dockerfile = text(f.dockerfile);
  if (f.builderImage !== before.builderImage) build.builder_image = text(f.builderImage);
  if (f.runImage !== before.runImage) build.run_image = text(f.runImage);
  if (f.target !== before.target) build.target = text(f.target);
  if (f.install !== before.install) build.install = text(f.install);
  if (f.build !== before.build) build.build = text(f.build);
  if (f.output !== before.output) build.output = text(f.output);
  if (f.buildStart !== before.buildStart) build.start = text(f.buildStart);
  if (f.watch !== before.watch) {
    const list = f.watch.split(/[,\n]/).map((p) => p.trim()).filter(Boolean);
    build.watch = list.length ? list : null;
  }
  if (f.packages !== before.packages) {
    const list = f.packages.split(/[\s,]+/).filter(Boolean);
    build.packages = list.length ? list : null;
  }
  if (f.buildTimeout !== before.buildTimeout) {
    const m = num(f.buildTimeout);
    build.timeout_s = m === null ? null : m * 60;
  }
  if (f.buildSize !== before.buildSize) build.size = f.buildSize === "small" ? null : (f.buildSize as "medium" | "large");
  if (f.submodules !== before.submodules) build.submodules = f.submodules ? true : null;
  if (f.submoduleRepos !== before.submoduleRepos) {
    const repos = f.submoduleRepos.split(/[\s,]+/).filter(Boolean);
    build.submodule_repos = repos.length ? repos : null;
  }
  if (f.lfs !== before.lfs) build.lfs = f.lfs ? true : null;
  if (f.otel !== before.otel) build.otel = f.otel ? true : null;
  if (Object.keys(build).length) patch.build = build;
  const run: Reset<Run> = {};
  if (f.type !== before.type) run.type = f.type;
  if (f.port !== before.port) run.port = num(f.port);
  if (f.start !== before.start) run.start = text(f.start);
  if (f.preDeploy !== before.preDeploy) run.pre_deploy = text(f.preDeploy);
  if (f.previewSeed !== before.previewSeed) run.preview_seed = text(f.previewSeed);
  if (f.teardown !== before.teardown) run.teardown = text(f.teardown);
  if (f.releaseAfter !== before.releaseAfter) run.release_after = text(f.releaseAfter);
  if (f.schedule !== before.schedule) run.schedule = text(f.schedule);
  if (f.timezone !== before.timezone) run.timezone = text(f.timezone);
  if (f.timeout !== before.timeout) run.timeout_s = num(f.timeout);
  if (f.retries !== before.retries) run.retries = num(f.retries);
  if (f.min !== before.min) run.min_instances = num(f.min);
  if (f.floors !== before.floors) run.schedule_scale = floorRules(f.floors);
  if (f.max !== before.max) run.max_instances = num(f.max);
  if (f.concurrency !== before.concurrency) run.concurrency = num(f.concurrency);
  if (f.queue !== before.queue) run.queue_s = num(f.queue);
  if (f.cpu !== before.cpu) run.cpu = f.cpu;
  if (f.memory !== before.memory) run.memory_mb = f.memory;
  if (f.healthPath !== before.healthPath) run.health_path = text(f.healthPath);
  if (f.healthTimeout !== before.healthTimeout) run.health_timeout_s = num(f.healthTimeout);
  if (f.healthEvery !== before.healthEvery) run.health_every_s = num(f.healthEvery);
  if (f.healthFailures !== before.healthFailures) run.health_failures = num(f.healthFailures);
  if (f.healthCommand !== before.healthCommand) run.health_command = text(f.healthCommand);
  if (f.drain !== before.drain) run.drain_s = num(f.drain);
  if (f.cpuTarget !== before.cpuTarget) run.cpu_target = num(f.cpuTarget);
  if (f.busyCpu !== before.busyCpu) run.busy_cpu = num(f.busyCpu);
  if (f.latencyTarget !== before.latencyTarget) run.latency_target_ms = num(f.latencyTarget);
  if (f.oidcAudiences !== before.oidcAudiences) {
    const list = f.oidcAudiences.split(/[,\s]+/).filter(Boolean);
    run.oidc_audiences = list.length ? list : null;
  }
  if (f.memoryTarget !== before.memoryTarget) run.memory_target = num(f.memoryTarget);
  if (f.alertMemory !== before.alertMemory || f.alertErrors !== before.alertErrors || f.alertP95 !== before.alertP95 || f.alertCapacity !== before.alertCapacity || f.alertLog !== before.alertLog || f.alertLogCount !== before.alertLogCount || f.alertCpu !== before.alertCpu || f.alertMetrics !== before.alertMetrics || f.alertAnomaly !== before.alertAnomaly || f.alertRoutes !== before.alertRoutes)
    run.alerts = {
      routes: routeAlerts(f.alertRoutes),
      ...(f.alertAnomaly ? { anomaly: true } : {}),
      cpu_pct: Number(f.alertCpu) || 0,
      metrics: metricAlerts(f.alertMetrics),
      memory_pct: Number(f.alertMemory) || 0,
      error_pct: Number(f.alertErrors) || 0,
      p95_ms: Number(f.alertP95) || 0,
      // Not in this form: kept as they are.
      ...(s.run.alerts?.slow_pct !== undefined && { slow_pct: s.run.alerts.slow_pct, slow_ms: s.run.alerts.slow_ms }),
      capacity_pct: Number(f.alertCapacity) || 0,
      ...(f.alertLog.trim() ? { log_match: f.alertLog.trim() } : {}),
      log_count: Number(f.alertLogCount) || 10,
    };
  if (f.logMetrics !== before.logMetrics) run.log_metrics = logMetrics(f.logMetrics);
  if (f.metricsPath !== before.metricsPath || f.metricsPort !== before.metricsPort)
    run.metrics = f.metricsPath.trim() ? { path: f.metricsPath.trim(), ...(num(f.metricsPort) ? { port: Number(f.metricsPort) } : {}) } : null;
  if (f.sloObjective !== before.sloObjective || f.sloLatency !== before.sloLatency || f.sloWindow !== before.sloWindow || f.sloRoutes !== before.sloRoutes) {
    const routes = routeSlos(f.sloRoutes);
    run.slo = f.sloObjective.trim() ? { objective: Number(f.sloObjective), ...(num(f.sloLatency) ? { latency_ms: Number(f.sloLatency) } : {}), ...(num(f.sloWindow) ? { window_days: Number(f.sloWindow) } : {}), ...(routes.length ? { routes } : {}) } : null;
  }
  if (f.rolloutSteps !== before.rolloutSteps || f.rolloutStep !== before.rolloutStep || f.rolloutErrors !== before.rolloutErrors || f.rolloutManual !== before.rolloutManual || f.rolloutChecks !== before.rolloutChecks || f.rolloutOverlap !== before.rolloutOverlap)
    run.rollout = {
      steps: f.rolloutOverlap ? (rolloutSteps(f.rolloutSteps) ?? []) : [],
      step_s: Number(f.rolloutStep) || 120,
      error_pct: Number(f.rolloutErrors) || 5,
      ...(f.rolloutManual ? { manual: true } : {}),
      ...(f.rolloutChecks ? { checks: true } : {}),
      ...(s.run.rollout?.slo_burn ? { slo_burn: s.run.rollout.slo_burn } : {}),
      ...(s.run.rollout?.p95_pct ? { p95_pct: s.run.rollout.p95_pct } : {}),
      ...(f.rolloutOverlap ? {} : { overlap: false }),
    };
  if (f.h2c !== before.h2c) run.h2c = f.h2c ? true : null;
  if (f.healthGrpc !== before.healthGrpc || f.healthGrpcService !== before.healthGrpcService) run.health_grpc = f.healthGrpc && f.h2c ? f.healthGrpcService.trim() : null;
  if (f.public !== before.public) run.public = f.public ? null : false;
  if (f.affinity !== before.affinity) run.affinity = f.affinity ? true : null;
  if (f.tcp !== before.tcp) run.tcp = f.tcp ? true : null;
  if (f.udp !== before.udp) run.udp = f.udp ? true : null;
  if (f.rollbackOnCrash !== before.rollbackOnCrash) run.rollback_on_crash = f.rollbackOnCrash ? true : null;
  if (f.rebuildOnBase !== before.rebuildOnBase) run.rebuild_on_base = f.rebuildOnBase ? true : null;
  if (f.skewProtection !== before.skewProtection) run.skew_protection = f.skewProtection ? true : null;
  if (f.blockOn !== before.blockOn) run.block_on = f.blockOn || null;
  if (f.restart !== before.restart || f.restartTries !== before.restartTries) {
    run.restart = f.restart === "always" ? null : f.restart;
    run.restart_tries = f.restart === "on_failure" ? num(f.restartTries) : null;
  }
  if (f.restartEvery !== before.restartEvery) run.restart_every_h = num(f.restartEvery);
  const scaleKeys = ["scaleStream", "scaleGroup", "scaleVhost", "scaleQueue", "scaleRedis", "scaleRedisKind", "scaleRedisName", "scaleDue", "scalePer", "scaleMetric"] as const;
  if (scaleKeys.some((k) => f[k] !== before[k])) {
    const per = f.scalePer.trim() ? { per_instance: Number(f.scalePer) } : {};
    const due = f.scaleRedisKind === "sidekiq" && f.scaleDue ? { due: true } : {};
    run.scale = f.scaleStream && f.scaleGroup.trim()
      ? { stream: f.scaleStream, group: f.scaleGroup.trim(), ...per }
      : f.scaleVhost && f.scaleQueue.trim()
        ? { vhost: f.scaleVhost, queue: f.scaleQueue.trim(), ...per }
        : f.scaleRedis && f.scaleRedisName.trim()
          ? { redis: f.scaleRedis, [f.scaleRedisKind]: f.scaleRedisName.trim(), ...due, ...per }
        : f.scaleMetric.trim()
          ? { metric: f.scaleMetric.trim(), ...per }
          : null;
  }
  if (f.pushStream !== before.pushStream || f.pushTopic !== before.pushTopic || f.pushGroup !== before.pushGroup || f.pushPath !== before.pushPath || f.pushDead !== before.pushDead || f.pushAuth !== before.pushAuth) {
    const [first, ...rest] = s.run.push ?? [];
    const rule = f.pushStream ? { ...first, stream: f.pushStream, topic: f.pushTopic.trim(), group: f.pushGroup.trim(), path: f.pushPath.trim(), dead_letter: f.pushDead.trim() || undefined, auth: f.pushAuth === "oidc" ? ("oidc" as const) : undefined } : null;
    if (rule && !rule.dead_letter) delete rule.max_attempts;
    const all = rule ? [rule, ...rest] : rest;
    run.push = all.length ? all : null;
  }
  if (f.suspendAfter !== before.suspendAfter) run.suspend_after_s = num(f.suspendAfter);
  if (f.sleepAfter !== before.sleepAfter) run.sleep_after_s = num(f.sleepAfter);
  if (f.volumeMount !== before.volumeMount || f.volumeSize !== before.volumeSize || f.volumeShared !== before.volumeShared || f.backupEvery !== before.backupEvery || f.backupKeep !== before.backupKeep) {
    // Unset both: the default schedule; one set takes the default for the other.
    const backups = f.backupEvery.trim() || f.backupKeep.trim() ? { every_hours: f.backupEvery.trim() ? Number(f.backupEvery) : 24, keep: f.backupKeep.trim() ? Number(f.backupKeep) : 7 } : undefined;
    run.volume = f.volumeMount.trim() ? { mount: f.volumeMount.trim(), size_gb: Number(f.volumeSize) || 1, ...(f.volumeShared ? { shared: true } : {}), ...(backups ? { backups } : {}) } : null;
  }
  if (Object.keys(run).length) patch.run = run;
  return patch;
}

/** A metric alert as Settings writes it: `queue_depth > 100 for 5m` (`sum` after it for their sum). */
export function metricAlertLine(m: MetricAlert): string {
  const op = m.above != null ? `> ${m.above}` : `< ${m.below ?? 0}`;
  return `${m.name} ${op}${m.minutes && m.minutes !== 3 ? ` for ${m.minutes}m` : ""}${m.sum ? " sum" : ""}`;
}

/** Lines of `name > n` or `name < n`, each with an optional `for Nm` and `sum`, as `alerts.metrics`
 *  (a line it can't read is left for the API to refuse whole, never dropped). */
export function metricAlerts(text: string): MetricAlert[] {
  return text
    .split("\n")
    .map((l) => l.trim())
    .filter(Boolean)
    .map((l) => {
      const m = /^(\S+)\s*([<>])\s*(-?[\d.]+)(?:\s+for\s+(\d+)m)?(\s+sum)?$/.exec(l);
      if (!m) return { name: l };
      const value = Number(m[3]);
      return { name: m[1], ...(m[2] === ">" ? { above: value } : { below: value }), ...(m[4] ? { minutes: Number(m[4]) } : {}), ...(m[5] ? { sum: true } : {}) };
    });
}

type Floor = NonNullable<Run["schedule_scale"]>[number];

/** A floor by the clock as Settings writes it, a line a window: `mon 08:00..fri 18:00=3 Europe/Berlin`. */
export function floorLines(r: Floor): string[] {
  return r.windows.map((w) => `${w.from}..${w.to}=${r.min_instances}${r.timezone ? ` ${r.timezone}` : ""}`);
}

/** `FROM..TO=N [ZONE]` lines as `run.schedule_scale`, windows with the same floor and zone as one
 *  rule (a line it can't read goes as a window with no end, for the API to refuse whole). */
export function floorRules(text: string): Floor[] {
  const rules: Floor[] = [];
  for (const l of text.split("\n").map((x) => x.trim()).filter(Boolean)) {
    const m = /^(.+?)\.\.(.+?)=(\d+)(?:\s+(\S+))?$/.exec(l);
    const [from, to, n, timezone] = m ? [m[1].trim(), m[2].trim(), Number(m[3]), m[4]] : [l, "", 0, undefined];
    const same = rules.find((r) => r.min_instances === n && r.timezone === timezone);
    if (same) same.windows.push({ from, to });
    else rules.push({ windows: [{ from, to }], min_instances: n, ...(timezone ? { timezone } : {}) });
  }
  return rules;
}

/** A route's objective as Settings writes it: `POST /api/checkout 99.9% p95 < 800ms`. */
export function routeSloLine(r: RouteSlo): string {
  return `${r.method ? `${r.method} ` : ""}${r.route} ${r.objective}%${r.latency_ms ? ` p95 < ${r.latency_ms}ms` : ""}`;
}

/** Lines of `[METHOD] /route N%` with an optional `p95 < Nms`, as `slo.routes` (a line it can't
 *  read goes as its route with no objective, for the API to refuse whole, never dropped). */
export function routeSlos(text: string): RouteSlo[] {
  return text
    .split("\n")
    .map((l) => l.trim())
    .filter(Boolean)
    .map((l) => {
      const m = /^(?:([A-Za-z]+)\s+)?(\/\S*)\s+([\d.]+)\s*%(?:\s+p95\s*<\s*(\d+)\s*ms)?$/.exec(l);
      if (!m) return { route: l, objective: 0 };
      return { route: m[2], ...(m[1] ? { method: m[1].toUpperCase() } : {}), objective: Number(m[3]), ...(m[4] ? { latency_ms: Number(m[4]) } : {}) };
    });
}

/** A route alert as Settings writes it: `POST /api/checkout 5xx >= 2% p95 >= 800ms`. */
export function routeAlertLine(r: RouteAlert): string {
  return `${r.method ? `${r.method} ` : ""}${r.route}${r.error_pct ? ` 5xx >= ${r.error_pct}%` : ""}${r.p95_ms ? ` p95 >= ${r.p95_ms}ms` : ""}`;
}

/** Lines of `[METHOD] /route` with `5xx >= n%` and/or `p95 >= nms`, as `alerts.routes` (a line it
 *  can't read goes as its route with no threshold, for the API to refuse whole, never dropped). */
export function routeAlerts(text: string): RouteAlert[] {
  return text
    .split("\n")
    .map((l) => l.trim())
    .filter(Boolean)
    .map((l) => {
      const m = /^(?:([A-Za-z]+)\s+)?(\/\S*)((?:\s+(?:5xx\s*>=?\s*\d+\s*%|p95\s*>=?\s*\d+\s*ms))+)$/.exec(l);
      if (!m) return { route: l };
      const errors = /5xx\s*>=?\s*(\d+)/.exec(m[3]);
      const p95 = /p95\s*>=?\s*(\d+)/.exec(m[3]);
      return { route: m[2], ...(m[1] ? { method: m[1].toUpperCase() } : {}), ...(errors ? { error_pct: Number(errors[1]) } : {}), ...(p95 ? { p95_ms: Number(p95[1]) } : {}) };
    });
}

/** `name: pattern` lines as `run.log_metrics` (a line with no name is its own pattern's). */
export function logMetrics(text: string): { name: string; pattern: string }[] {
  return text
    .split("\n")
    .map((l) => l.trim())
    .filter(Boolean)
    .map((l) => {
      const at = l.indexOf(":");
      return at > 0 ? { name: l.slice(0, at).trim(), pattern: l.slice(at + 1).trim() } : { name: l.toLowerCase().replace(/[^a-z0-9]+/g, "_").replace(/^_+|_+$/g, ""), pattern: l };
    });
}

const NUMERIC: (keyof Form)[] = ["scalePer", "port", "timeout", "retries", "min", "max", "concurrency", "queue", "healthTimeout", "healthEvery", "healthFailures", "drain", "cpuTarget", "busyCpu", "latencyTarget", "memoryTarget", "suspendAfter", "sleepAfter", "volumeSize", "backupEvery", "backupKeep", "alertMemory", "alertErrors", "alertP95", "sloObjective", "sloLatency", "sloWindow", "metricsPort", "alertCapacity", "alertLogCount", "alertCpu", "rolloutStep", "rolloutErrors", "restartTries", "restartEvery"];

/** A rollout's steps as typed (`10, 50`): increasing percents 1–99, at most five; null when they aren't. */
export function rolloutSteps(v: string): number[] | null {
  const parts = v.split(/[,\s%]+/).filter(Boolean);
  const steps = parts.map(Number);
  const ok = steps.length <= 5 && steps.every((n, i) => Number.isInteger(n) && n >= 1 && n <= 99 && (i === 0 || n > steps[i - 1]!));
  return ok ? steps : null;
}

/** Source, build and run settings, saved together; deleting the service at the bottom. */
export function SettingsTab({
  service,
  env,
  projectName,
  runner,
  onDeleted,
  onEnvDeleted,
  prices,
}: {
  service: Service;
  env: Environment | null;
  /** roll's prices, for the estimate under the size. */
  prices?: Prices | null;
  projectName: string;
  runner: Runner;
  onDeleted: () => void;
  onEnvDeleted: () => void;
}) {
  // Unsaved settings outlive a tab switch (lib/drafts.ts), with what rolld had when they were
  // made, so a remount rebases them as an open page does.
  const [form, setForm] = useDraft<Form>(`service-settings:${service.id}:form`, () => formOf(service));
  const [baseDraft, setBaseDraft] = useDraft<Form>(`service-settings:${service.id}:base`, () => formOf(service));
  const base = useRef<Form>(baseDraft);
  const [deleting, setDeleting] = useState(false);
  const [moveTo, setMoveTo] = useState("");
  // A save (or someone else's, or a panel's beside it) brings what wasn't edited to what rolld
  // has, and keeps what was; polls that change nothing don't.
  const saved = JSON.stringify([service.name, service.source, service.build, service.run]);
  useEffect(() => {
    const next = formOf(service);
    setForm((f) => rebase(f, base.current, next));
    base.current = next;
    setBaseDraft(next);
  }, [saved]); // eslint-disable-line react-hooks/exhaustive-deps
  const patch = useMemo(() => patchOf(service, form), [service, form]);
  const dirty = Object.keys(patch).length > 0;
  useLeaveGuard(dirty);
  // A push rule needs all of it before it's saved.
  const pushIncomplete = !!form.pushStream && (!form.pushTopic.trim() || !form.pushGroup.trim() || !form.pushPath.trim().startsWith("/"));
  const set = <K extends keyof Form>(k: K, v: Form[K]) => setForm((f) => ({ ...f, [k]: NUMERIC.includes(k) && typeof v === "string" ? v.replace(/[^\d.]/g, "") : v }));
  const t = (k: keyof Form, placeholder?: string, mono = true) => (
    <input value={form[k] as string} onChange={(e) => set(k, e.target.value)} placeholder={placeholder} className={`${input} w-full ${mono ? "font-mono text-[12px]" : ""}`} spellCheck={false} />
  );
  const web = form.type === "web";
  // A worker can follow a stream of its own project.
  const ws = useWorkspace();
  const ofKind = (kind: string) =>
    (ws.projects.find((p) => p.id === service.project)?.resources ?? [])
      .filter((r) => r.kind === kind)
      .map((r) => ({ ref: r.ref, name: ws.inventory.get(resourceKey(r))?.name ?? r.ref }));
  const streams = ofKind("stream");
  const queues = ofKind("queue");
  const redises = ofKind("redis");

  const sections: [string, string][] = [
    ["service", "Service"],
    ...(form.sourceKind !== "image" ? ([["build", "Build"]] as [string, string][]) : []),
    ["run", "Run"],
    ...(form.type !== "cron" ? ([["scaling", "Scaling"]] as [string, string][]) : []),
    ["identity", "Identity"],
    ["health", "Health and alerts"],
    ...(web ? ([["networking", "Networking"], ["rollout", "Rollout"]] as [string, string][]) : []),
    ...(form.type !== "cron" ? ([["sidecars", "Sidecars"]] as [string, string][]) : []),
    ...(env ? ([["environment", "Environment"]] as [string, string][]) : []),
  ];
  const project: [string, string][] = [["project", "Notifications and limits"]];

  return (
    <div className="lg:grid lg:grid-cols-[9.5rem_minmax(0,1fr)] lg:gap-8">
      <SectionNav sections={sections} project={project} />
      <div className="min-w-0 space-y-6">
        <Section id="service" title="Service">
          <Grid>
            <Field label="Name" hint={SERVICE_NAME.test(form.name) ? "part of its URL" : "1–32 of a–z, 0–9 and -"}>
              {t("name")}
            </Field>
            <Field label="Source">
              <Segmented
                value={form.sourceKind}
                options={[
                  { label: "repo", value: "repo" },
                  { label: "git url", value: "git" },
                  { label: "image", value: "image" },
                  { label: "upload", value: "upload" },
                ]}
                onChange={(v) => set("sourceKind", v)}
              />
            </Field>
            {form.sourceKind === "repo" && (
              <>
                <Field label="Repository" hint="owner/name in roll code">
                  {t("repo", "acme/site")}
                </Field>
                <Field label="Root directory" hint="optional">
                  {t("root", "apps/web")}
                </Field>
              </>
            )}
            {form.sourceKind === "git" && (
              <>
                <Field label="Git URL" hint="each new commit on the branch deploys (a private one: its login below)">
                  {t("url", "https://github.com/owner/name")}
                </Field>
                <Field label="Root directory" hint="optional">
                  {t("root", "apps/web")}
                </Field>
              </>
            )}
            {form.sourceKind === "image" && (
              <Field label="Image" hint="its digest is pinned per deploy">
                {t("image", "docker.io/library/nginx:1.27")}
              </Field>
            )}
            {form.sourceKind === "upload" && <p className="self-end text-[12px] text-subtle">Deploys come from <code className="font-mono text-muted">roll up</code>.</p>}
          </Grid>
          {service.source.kind === "image" && <RegistryLogin service={service} runner={runner} />}
          {service.source.kind === "git" && <GitLogin service={service} runner={runner} />}
          {service.source.kind === "git" && <GitHubApp service={service} runner={runner} />}
        </Section>

        {form.sourceKind !== "image" && (
          <Section id="build" title="Build">
            <Grid>
              <Field label="Builder" hint={form.builder === "dockerfile" ? "use the Dockerfile below" : form.builder === "buildpacks" ? "Cloud Native Buildpacks: the builder's buildpacks detect and build it" : "detect; a Dockerfile wins"}>
                <Segmented
                  value={form.builder}
                  options={[
                    { label: "auto", value: "auto" },
                    { label: "dockerfile", value: "dockerfile" },
                    { label: "buildpacks", value: "buildpacks" },
                  ]}
                  onChange={(v) => set("builder", v)}
                />
              </Field>
              {form.builder === "buildpacks" && (
                <Field label="Builder image" hint="empty: Heroku's heroku/builder:24, pinned">
                  {t("builderImage", "heroku/builder:24")}
                </Field>
              )}
              {form.builder === "buildpacks" && (
                <Field label="Run image" hint="what the app runs on; empty: the builder's run image (another builder's own image)">
                  {t("runImage", "heroku/heroku:24")}
                </Field>
              )}
              {form.builder === "dockerfile" && <Field label="Dockerfile">{t("dockerfile", "Dockerfile")}</Field>}
              {form.builder === "dockerfile" && (
                <Field label="Stage" hint="a multi-stage Dockerfile's stage to build (--target); empty: its last">
                  {t("target", "its last stage")}
                </Field>
              )}
              <Field label="Install command" hint="overrides the detected one">
                {t("install", "detected")}
              </Field>
              <Field label="Build command">{t("build", "detected")}</Field>
              <Field label="Output directory" hint="a static build's files (dist, out, public): served as a static site">
                {t("output", "detected")}
              </Field>
              <Field label="Image's start command" hint="baked into the image at the build">
                {t("buildStart", "detected")}
              </Field>
              <Field label="System packages" hint="installed in the generated image (apt, or apk on Alpine)">
                {t("packages", "ffmpeg chromium")}
              </Field>
              <Field label="Build timeout" hint="minutes, 1–360; held to the node's own limit">
                {t("buildTimeout", "the node's (30)")}
              </Field>
              <Field label="Build machine" hint="its minutes count by size on the fleet's builders">
                <select value={form.buildSize} onChange={(e) => set("buildSize", e.target.value)} className={`${input} w-full`}>
                  <option value="small">Small: 2 vCPU, 4 GiB</option>
                  <option value="medium">Medium: 4 vCPU, 8 GiB</option>
                  <option value="large">Large: 8 vCPU, 16 GiB</option>
                </select>
              </Field>
              {(form.sourceKind === "repo" || form.sourceKind === "git") && (
                <Field label="Watch paths" hint="a push deploys only when it changes one">
                  {t("watch", "apps/web/**, packages/ui/**")}
                </Field>
              )}
              {(form.sourceKind === "git" || form.sourceKind === "repo") && (
                <Field label="Submodules" hint={form.sourceKind === "repo" ? "fetched at the commits the repo pins: public URLs, public roll code repos and the private ones named below" : "fetched at the commits the repository pins, from their own public URLs"}>
                  <select value={form.submodules ? "on" : "off"} onChange={(e) => set("submodules", e.target.value === "on")} className={`${input} w-full`}>
                    <option value="off">Left out</option>
                    <option value="on">Fetched into the build</option>
                  </select>
                </Field>
              )}
              {form.sourceKind === "repo" && form.submodules && (
                <Field label="Private submodule repos" hint="roll code repos you can read that its submodules may come from">
                  {t("submoduleRepos", "acme/lib, acme/ui")}
                </Field>
              )}
              {(form.sourceKind === "git" || form.sourceKind === "repo" || form.sourceKind === "upload") && (
                <Field label="OpenTelemetry agent" hint="Node's or Python's, in its image; started while its traces are on">
                  <select value={form.otel ? "on" : "off"} onChange={(e) => set("otel", e.target.value === "on")} className={`${input} w-full`}>
                    <option value="off">None (an SDK of its own)</option>
                    <option value="on">Added at build</option>
                  </select>
                </Field>
              )}
              {form.sourceKind === "git" && (
                <Field label="Git LFS" hint="objects fetched in place of their pointers, checked against them">
                  <select value={form.lfs ? "on" : "off"} onChange={(e) => set("lfs", e.target.value === "on")} className={`${input} w-full`}>
                    <option value="off">Pointers as they are</option>
                    <option value="on">Objects fetched</option>
                  </select>
                </Field>
              )}
            </Grid>
            {(service.source.kind === "repo" || service.source.kind === "git") && env && (
              <div className="flex flex-wrap items-center justify-between gap-3 border-t border-line px-5 py-4">
                <p className="text-[13px] text-muted">For a build a stale cached layer keeps breaking: no cached layers, base images pulled again, the dependency caches empty.</p>
                <button type="button" className={btn} disabled={runner.busy !== null} onClick={() => void runner.run("deploy", () => appsApi.deploy(service.id, env.name, { no_cache: true }))}>
                  Deploy without the cache
                </button>
              </div>
            )}
          </Section>
        )}

        <Section id="run" title="Run">
          <Grid>
            <Field label="Type" hint={web ? "serves HTTP, scales to zero" : form.type === "worker" ? "always running" : "runs on a schedule"}>
              <Segmented
                value={form.type}
                options={[
                  { label: "web", value: "web" },
                  { label: "worker", value: "worker" },
                  { label: "cron", value: "cron" },
                ]}
                onChange={(v) => set("type", v)}
              />
            </Field>
            {web && (
              <Field label="Port" hint="PORT is set to it">
                {t("port", "from the plan, else 8080")}
              </Field>
            )}
            <Field label="Run command" hint="what runs, over the image's own (no rebuild)">
              {t("start", "the image's")}
            </Field>
            {form.type !== "cron" && (
              <Field label="Pre-deploy command" hint="runs before each switch: a failure stops the deploy">
                {t("preDeploy", "npx prisma migrate deploy")}
              </Field>
            )}
            {form.type !== "cron" && (
              <Field label="Preview seed" hint="once in a preview after its first deploy goes live: fills its own databases (roll.toml's at the default branch wins)">
                {t("previewSeed", "rails db:seed")}
              </Field>
            )}
            {form.type !== "cron" && (
              <Field label="Preview teardown" hint="once before a preview is deleted, two minutes at most: its webhooks or OAuth clients removed">
                {t("teardown", "node scripts/teardown.js")}
              </Field>
            )}
            {form.type !== "cron" && (
              <Field label="Goes live after" hint="another service of the project: a push's deploy waits for its release (pre-deploy, then live)">
                {t("releaseAfter", "web")}
              </Field>
            )}
            {form.type === "cron" && (
              <>
                <Field label="Schedule" hint="five fields, in its time zone">
                  {t("schedule", "*/15 * * * *")}
                </Field>
                <Field label="Time zone" hint="IANA, its daylight saving kept; empty: UTC">
                  {t("timezone", "Europe/Budapest")}
                </Field>
                <Field label="Timeout (s)" hint="a run's limit">
                  {t("timeout", "3600")}
                </Field>
                <Field label="Retries" hint="a failed run tried again, 0–5; only the last failure notifies">
                  {t("retries", "0")}
                </Field>
              </>
            )}
            <Field label="CPU" hint="vCPU per instance">
              <select value={form.cpu} onChange={(e) => set("cpu", Number(e.target.value))} className={`${input} w-full`}>
                {(CPU.includes(form.cpu) ? CPU : [...CPU, form.cpu].sort((a, b) => a - b)).map((c) => (
                  <option key={c} value={c}>
                    {c} vCPU
                  </option>
                ))}
              </select>
            </Field>
            <Field label="Memory" hint="per instance">
              <select value={form.memory} onChange={(e) => set("memory", Number(e.target.value))} className={`${input} w-full`}>
                {(MEMORY.includes(form.memory) ? MEMORY : [...MEMORY, form.memory].sort((a, b) => a - b)).map((m) => (
                  <option key={m} value={m}>
                    {mb(m)}
                  </option>
                ))}
              </select>
            </Field>
            {prices && <Estimate prices={prices} cpu={form.cpu} memoryMb={form.memory} min={form.type === "cron" ? 0 : Number(form.min) || 0} />}
            {form.type === "worker" && (
              <>
                <Field label="Restart" hint="when it stops; a deploy or a restart starts fresh ones whatever it says">
                  <select value={form.restart} onChange={(e) => set("restart", e.target.value as Form["restart"])} className={`${input} w-full`}>
                    <option value="always">Always</option>
                    <option value="on_failure">On failure</option>
                    <option value="never">Never</option>
                  </select>
                </Field>
                {form.restart === "on_failure" && (
                  <Field label="Tries" hint="failures in a row before it's left stopped">
                    {t("restartTries", "10")}
                  </Field>
                )}
              </>
            )}
            {form.type !== "cron" && (
              <Field label="Restart every (h)" hint="6–168: each instance replaced at that age, one at a time, so a slow leak never builds to a crash; empty: never">
                {t("restartEvery", "off")}
              </Field>
            )}
            <Field label="Volume mount" hint={form.volumeShared ? "optional; every instance mounts it" : "optional; one instance at most, unless shared"}>
              {t("volumeMount", "/data")}
            </Field>
            {form.volumeMount.trim() && (
              <Field label="Instances that mount it" hint="shared: many instances and overlapping deploys write it at once (no SQLite)">
                <select value={form.volumeShared ? "all" : "one"} onChange={(e) => set("volumeShared", e.target.value === "all")} className={`${input} w-full`}>
                  <option value="one">One (the old stops before the new starts)</option>
                  <option value="all">Every instance (shared)</option>
                </select>
              </Field>
            )}
            {form.volumeMount.trim() && (
              <Field label="Volume size (GB)" hint="what it's billed and planned at; a host without disk quotas doesn't stop it growing past">
                {t("volumeSize", "1")}
              </Field>
            )}
            {form.volumeMount.trim() && (
              <>
                <Field label="Back up every (hours)" hint="1–168; 0 by hand only">
                  {t("backupEvery", "24")}
                </Field>
                <Field label="Backups kept" hint="1–90, scheduled and by hand">
                  {t("backupKeep", "7")}
                </Field>
              </>
            )}
          </Grid>
        </Section>

        {form.type !== "cron" && (
          <Section id="scaling" title="Scaling">
            <Grid>
              <Field label="Min instances" hint={web ? "0 scales to zero" : "at least 1"}>
                {t("min", "0")}
              </Field>
              <Field label="Max instances" hint={form.volumeMount ? "1 with a volume" : undefined}>
                {t("max", "3")}
              </Field>
              <Field label="Floors by the clock" hint="from..to=instances, one a line, a time zone after it (UTC if none): at least that many in each weekly window">
                <textarea value={form.floors} onChange={(e) => set("floors", e.target.value)} rows={2} placeholder="mon 08:00..fri 18:00=3 Europe/Berlin" className={`${input} w-full font-mono text-[12px]`} spellCheck={false} />
              </Field>
              {web && (
                <>
                  <Field label="Concurrency" hint="requests in flight per instance">
                    {t("concurrency", "50")}
                  </Field>
                  <Field label="Queue at the limit (s)" hint="all at max and busy: wait this long, then 429; empty: past concurrency">
                    {t("queue", "")}
                  </Field>
                  <Field label="CPU target (%)" hint="another instance while they average over it for a minute; empty: requests only">
                    {t("cpuTarget", "70")}
                  </Field>
                  <Field label="p95 target (ms)" hint="another instance while a window's p95 is over it; empty: not on latency">
                    {t("latencyTarget", "300")}
                  </Field>
                  <Field label="Memory target (%)" hint="of each instance's memory, the same way; empty: not on memory">
                    {t("memoryTarget", "80")}
                  </Field>
                  <Field label="Busy over CPU (%)" hint="an instance working after its answer stays awake; empty: requests only">
                    {t("busyCpu", "20")}
                  </Field>
                  <Field label="Suspend after (s)" hint="idle; 0 never suspends">
                    {t("suspendAfter", "30")}
                  </Field>
                  <Field label="Sleep after (s)" hint="idle; stopped costs nothing">
                    {t("sleepAfter", "600")}
                  </Field>
                  <Field label="Push a stream" hint={streams.length ? "each record POSTed to a path; the group's offset moves on a 2xx" : "a stream on this project can push its records here"}>
                    <select value={form.pushStream} onChange={(e) => set("pushStream", e.target.value)} className={`${input} w-full`} disabled={!streams.length && !form.pushStream}>
                      <option value="">No</option>
                      {streams.map((s) => (
                        <option key={s.ref} value={s.ref}>
                          {s.name}
                        </option>
                      ))}
                    </select>
                  </Field>
                  {form.pushStream && (
                    <>
                      <Field label="Topic">{t("pushTopic", "orders")}</Field>
                      <Field label="Consumer group">{t("pushGroup", "web")}</Field>
                      <Field label="Path" hint="POSTed in production">{t("pushPath", "/events")}</Field>
                      <Field label="Dead-letter topic" hint="after 5 failed tries; none: tried until taken">{t("pushDead", "orders-dead")}</Field>
                      <Field label="Signed with" hint="the bearer token the app checks">
                        <select value={form.pushAuth} onChange={(e) => set("pushAuth", e.target.value)} className={`${input} w-full`}>
                          <option value="">CRON_SECRET</option>
                          <option value="oidc">roll's OIDC token</option>
                        </select>
                      </Field>
                    </>
                  )}
                  {(service.run.push?.length ?? 0) > 1 && <p className="col-span-full text-[12px] text-subtle">And {(service.run.push?.length ?? 1) - 1} more set through the API, kept as they are.</p>}
                  {(service.run.push?.length ?? 0) > 0 && <PushStatus service={service.id} envs={[...new Set((service.run.push ?? []).map((p) => p.environment ?? "production"))]} />}
                </>
              )}
              {form.type === "worker" && (
                <>
                  <Field label="Follow a stream" hint={streams.length ? "instances follow a consumer group's lag" : "a stream on this project can drive it"}>
                    <select value={form.scaleStream} onChange={(e) => set("scaleStream", e.target.value)} className={`${input} w-full`} disabled={!streams.length && !form.scaleStream}>
                      <option value="">No: run min instances</option>
                      {streams.map((s) => (
                        <option key={s.ref} value={s.ref}>
                          {s.name}
                        </option>
                      ))}
                    </select>
                  </Field>
                  {!form.scaleStream && (queues.length > 0 || form.scaleVhost) && (
                    <Field label="Or follow a queue" hint="instances follow the messages it holds">
                      <select value={form.scaleVhost} onChange={(e) => set("scaleVhost", e.target.value)} className={`${input} w-full`}>
                        <option value="">No</option>
                        {queues.map((q) => (
                          <option key={q.ref} value={q.ref}>
                            {q.name}
                          </option>
                        ))}
                      </select>
                    </Field>
                  )}
                  {!form.scaleStream && !form.scaleVhost && (redises.length > 0 || form.scaleRedis) && (
                    <Field label="Or follow a Redis queue" hint="instances follow the jobs a list holds: Sidekiq's, BullMQ's, Celery's">
                      <select value={form.scaleRedis} onChange={(e) => set("scaleRedis", e.target.value)} className={`${input} w-full`}>
                        <option value="">No</option>
                        {redises.map((r) => (
                          <option key={r.ref} value={r.ref}>
                            {r.name}
                          </option>
                        ))}
                      </select>
                    </Field>
                  )}
                  {!form.scaleStream && !form.scaleVhost && !form.scaleRedis && (
                    <Field label="Or follow its own gauge" hint="a metric it reports (Prometheus or OpenTelemetry): a queue's depth, jobs in flight">
                      {t("scaleMetric", "queue_depth")}
                    </Field>
                  )}
                  {(form.scaleStream || form.scaleVhost || form.scaleRedis || form.scaleMetric.trim()) && (
                    <>
                      {form.scaleStream && <Field label="Consumer group">{t("scaleGroup", "billing")}</Field>}
                      {!form.scaleStream && form.scaleVhost && <Field label="Queue">{t("scaleQueue", "jobs")}</Field>}
                      {!form.scaleStream && !form.scaleVhost && form.scaleRedis && (
                        <>
                          <Field label="Queue kind" hint={REDIS_QUEUE_HINTS[form.scaleRedisKind]}>
                            <select value={form.scaleRedisKind} onChange={(e) => set("scaleRedisKind", e.target.value as RedisQueueKind)} className={`${input} w-full`}>
                              <option value="sidekiq">Sidekiq</option>
                              <option value="bullmq">BullMQ</option>
                              <option value="celery">Celery</option>
                              <option value="list">A list</option>
                            </select>
                          </Field>
                          <Field label={form.scaleRedisKind === "list" ? "Key" : "Queue"}>{t("scaleRedisName", form.scaleRedisKind === "list" ? "jobs" : "default")}</Field>
                          {form.scaleRedisKind === "sidekiq" && (
                            <Field label="Due jobs" hint="its scheduled and retried jobs whose time has come">
                              <select value={form.scaleDue ? "yes" : "no"} onChange={(e) => set("scaleDue", e.target.value === "yes")} className={`${input} w-full`}>
                                <option value="no">The queue only</option>
                                <option value="yes">Count them too</option>
                              </select>
                            </Field>
                          )}
                        </>
                      )}
                      <Field
                        label={form.scaleStream || form.scaleVhost ? "Messages per instance" : form.scaleRedis ? "Jobs per instance" : "Per instance"}
                        hint={form.scaleStream ? "behind, before another starts" : form.scaleVhost || form.scaleRedis ? "queued, before another starts" : "of the gauge, before another starts"}
                      >
                        {t("scalePer", form.scaleStream || form.scaleVhost || form.scaleRedis ? "1000" : "10")}
                      </Field>
                    </>
                  )}
                </>
              )}
            </Grid>
          </Section>
        )}

        <Section id="identity" title="Identity">
          <Grid>
            <Field label="OIDC audiences" hint="its instances read roll's token for these at $ROLL_OIDC_URL (?aud=, the first by default): clouds trust it, no key in the app">
              {t("oidcAudiences", "sts.amazonaws.com")}
            </Field>
          </Grid>
        </Section>

        <Section id="health" title="Health and alerts">
          <Grid>
            {web && (
              <>
                <Field label="Health check path" hint="checked at each deploy and while running; none: the port accepting">
                  {t("healthPath", "/healthz")}
                </Field>
                <Field label="Health timeout (s)">{t("healthTimeout", "60")}</Field>
              </>
            )}
            {form.type === "worker" && (
              <Field label="Health command" hint="run in each instance; exit 0 is healthy, so a hung consumer is replaced">
                {t("healthCommand", "test -f /tmp/alive")}
              </Field>
            )}
            {(web || form.type === "worker") && (
              <>
                <Field label="Check every (s)" hint="while running; empty: 10">
                  {t("healthEvery", "10")}
                </Field>
                <Field label="Failures before it's replaced" hint="in a row; empty: 3">
                  {t("healthFailures", "3")}
                </Field>
              </>
            )}
            {web && (
              <>
                <Field label="Alert: 5xx share (%)" hint="of five minutes' requests; 0 off">
                  {t("alertErrors", "5")}
                </Field>
                <Field label="Alert: p95 latency (ms)" hint="in three of five minutes; 0 off">
                  {t("alertP95", "0")}
                </Field>
                <Field label="Alerts on one route" hint="[method] /route (as Routes shows it, or /api/*) with 5xx >= n% and/or p95 >= n ms, one a line; over five minutes">
                  <textarea value={form.alertRoutes} onChange={(e) => set("alertRoutes", e.target.value)} rows={2} placeholder="POST /api/checkout 5xx >= 2% p95 >= 800ms" className={`${input} w-full font-mono text-[12px]`} spellCheck={false} />
                </Field>
                <Field label="Metrics from its log" hint="name: pattern, one a line; each minute, the lines holding it (any case) as a gauge">
                  <textarea value={form.logMetrics} onChange={(e) => set("logMetrics", e.target.value)} rows={2} placeholder="payments_failed: payment failed" className={`${input} w-full font-mono text-[12px]`} spellCheck={false} />
                </Field>
                <Field label="Alerts on its own gauges" hint="name > n or name < n, one a line; for 1–5m running (default 3), sum to add their series">
                  <textarea value={form.alertMetrics} onChange={(e) => set("alertMetrics", e.target.value)} rows={2} placeholder="queue_depth > 1000 for 5m" className={`${input} w-full font-mono text-[12px]`} spellCheck={false} />
                </Field>
                <Field label="Metrics endpoint" hint="its Prometheus path, scraped every 15 s while it runs; empty: none">
                  {t("metricsPath", "/metrics")}
                </Field>
                {form.metricsPath.trim() && (
                  <Field label="Metrics port" hint="empty: its own port">
                    {t("metricsPort", "9091")}
                  </Field>
                )}
                <Field label="Objective (%)" hint="of requests not 5xx, e.g. 99.9; alerts when its error budget burns fast; empty: none">
                  {t("sloObjective", "99.9")}
                </Field>
                {form.sloObjective.trim() && (
                  <>
                    <Field label="Objective: p95 under (ms)" hint="the same share of minutes; empty: requests only">
                      {t("sloLatency", "300")}
                    </Field>
                    <Field label="Objective: window (days)" hint="1–60; empty: 28">
                      {t("sloWindow", "28")}
                    </Field>
                    <Field label="Objectives for one route" hint="[method] /route n%, and p95 < n ms, one a line (at most 5); each burns on its own">
                      <textarea value={form.sloRoutes} onChange={(e) => set("sloRoutes", e.target.value)} rows={2} placeholder="POST /api/checkout 99.95% p95 < 800ms" className={`${input} w-full font-mono text-[12px]`} spellCheck={false} />
                    </Field>
                  </>
                )}
                <Field label="Alert when it's unusual for the hour" hint="traffic dropping, errors or p95 rising against the same hour over the last four weeks">
                  <select value={form.alertAnomaly ? "on" : "off"} onChange={(e) => set("alertAnomaly", e.target.value === "on")} className={`${input} w-full`}>
                    <option value="off">Off</option>
                    <option value="on">On</option>
                  </select>
                </Field>
                <Field label="Alert: over capacity (%)" hint="of five minutes' requests finding every instance busy at max instances; 0 off">
                  {t("alertCapacity", "10")}
                </Field>
              </>
            )}
            <Field label="Alert: memory (%)" hint="of its limit, five minutes; 0 off">
              {t("alertMemory", "90")}
            </Field>
            <Field label="Alert: CPU (%)" hint="of each instance's vCPU, five minutes; 0 off">
              {t("alertCpu", "0")}
            </Field>
            <Field label="A crash loop after a deploy" hint="within ten minutes of going live">
              <select value={form.rollbackOnCrash ? "back" : "stay"} onChange={(e) => set("rollbackOnCrash", e.target.value === "back")} className={`${input} w-full`}>
                <option value="stay">Stays (an alert)</option>
                <option value="back">Rolls back to the one before</option>
              </select>
            </Field>
            {web && (
              <Field label="A page loaded before a deploy" hint="its requests name their deployment: x-deployment-id, ?dpl=, or the cookie roll sets">
                <select value={form.skewProtection ? "keep" : "live"} onChange={(e) => set("skewProtection", e.target.value === "keep")} className={`${input} w-full`}>
                  <option value="live">Talks to what's live</option>
                  <option value="keep">Keeps its deployment for a day (skew protection)</option>
                </select>
              </Field>
            )}
            {service.source.kind !== "image" && (
              <Field label="When a base image is updated" hint="its registry moves the tag it builds on (a security fix)">
                <select value={form.rebuildOnBase ? "build" : "say"} onChange={(e) => set("rebuildOnBase", e.target.value === "build")} className={`${input} w-full`}>
                  <option value="say">Says so</option>
                  <option value="build">Builds the same revision again</option>
                </select>
              </Field>
            )}
            <Field label="Known vulnerabilities" hint="its image is scanned each deploy and daily; a hold scans before it goes live">
              <select value={form.blockOn} onChange={(e) => set("blockOn", e.target.value as Form["blockOn"])} className={`${input} w-full`}>
                <option value="">Never hold a deploy</option>
                <option value="critical">Hold a deploy with a critical one</option>
                <option value="high">Hold one with a high or critical</option>
              </select>
            </Field>
            <Field label="Alert: its log says" hint="text in its output (any case); empty: off">
              {t("alertLog", "panic")}
            </Field>
            {form.alertLog.trim() && (
              <Field label="Times in five minutes" hint="how often before it's an alert">
                {t("alertLogCount", "10")}
              </Field>
            )}
          </Grid>
          {env && <Silences service={service.id} env={env.name} runner={runner} />}
        </Section>

        {web && (
          <Section id="networking" title="Networking">
            <Grid>
              <Field label="Reachable" hint={form.public ? "its URL and custom domains answer anyone" : "no public URL: only this project's services reach it"}>
                <select value={form.public ? "public" : "private"} onChange={(e) => set("public", e.target.value === "public")} className={`${input} w-full`}>
                  <option value="public">Public URL</option>
                  <option value="private">Private network only</option>
                </select>
              </Field>
              <Field label="HTTP version to the app" hint="h2c: HTTP/2 without TLS, as a gRPC server speaks">
                <select value={form.h2c ? "h2c" : "http1"} onChange={(e) => set("h2c", e.target.value === "h2c")} className={`${input} w-full`}>
                  <option value="http1">HTTP/1.1</option>
                  <option value="h2c">HTTP/2 (h2c)</option>
                </select>
              </Field>
              {form.h2c && (
                <Field label="Health check" hint="gRPC: grpc.health.v1's check must answer SERVING, in place of the health path">
                  <select value={form.healthGrpc ? "grpc" : "http"} onChange={(e) => set("healthGrpc", e.target.value === "grpc")} className={`${input} w-full`}>
                    <option value="http">Its health path</option>
                    <option value="grpc">gRPC health service</option>
                  </select>
                </Field>
              )}
              {form.h2c && form.healthGrpc && (
                <Field label="gRPC service checked" hint="its full name; empty: the server as a whole">
                  {t("healthGrpcService", "acme.Orders")}
                </Field>
              )}
              <Field label="HTTP, TCP or UDP" hint="TCP or UDP: a port of its own per environment, no HTTP names (a game server, MQTT, DNS)">
                <select
                  value={form.udp ? "udp" : form.tcp ? "tcp" : "http"}
                  onChange={(e) => {
                    set("tcp", e.target.value === "tcp");
                    set("udp", e.target.value === "udp");
                  }}
                  className={`${input} w-full`}
                >
                  <option value="http">HTTP</option>
                  <option value="tcp">TCP</option>
                  <option value="udp">UDP</option>
                </select>
              </Field>
              <Field label="Session affinity" hint="each visitor stays on one instance while it's up (a cookie)">
                <select value={form.affinity ? "on" : "off"} onChange={(e) => set("affinity", e.target.value === "on")} className={`${input} w-full`}>
                  <option value="off">Off</option>
                  <option value="on">On</option>
                </select>
              </Field>
              <Field label="Request timeout (s)" hint="a request unanswered by then is a 504; empty: 300">
                {t("timeout", "300")}
              </Field>
            </Grid>
            {env && <CachePurge service={service.id} env={env.name} runner={runner} />}
            <div className="border-t border-line px-5 py-4">
              <OutboundIpsSetting />
            </div>
          </Section>
        )}

        {web && (
          <Section id="rollout" title="Rollout">
            <Grid>
              <Field label="Drain (s)" hint="a replaced instance finishes its requests, then gets SIGTERM; killed when it's up">
                {t("drain", "30")}
              </Field>
              {!form.volumeMount.trim() && (
                <Field label="During a deploy" hint={form.rolloutOverlap ? "the new instances start beside the old ones: no gap" : "the old ones stop first, so two never run at once (a bot, a scheduler)"}>
                  <select value={form.rolloutOverlap ? "overlap" : "alone"} onChange={(e) => set("rolloutOverlap", e.target.value === "overlap")} className={`${input} w-full`}>
                    <option value="overlap">New beside old</option>
                    <option value="alone">Old stops first</option>
                  </select>
                </Field>
              )}
              {!form.volumeMount.trim() && form.rolloutOverlap && (
                <Field label="Gradual rollout (%)" hint={rolloutSteps(form.rolloutSteps) ? "shares of requests a new deployment takes in turn; empty: at once" : "increasing percents, 1–99, up to five"}>
                  {t("rolloutSteps", "10, 50")}
                </Field>
              )}
              {!form.volumeMount.trim() && form.rolloutOverlap && form.rolloutSteps.trim() && (
                <>
                  <Field label="Each step (s)">{t("rolloutStep", "120")}</Field>
                  <Field label="Roll back at 5xx (%)" hint="of its requests in a step, and more than the old one">
                    {t("rolloutErrors", "5")}
                  </Field>
                  <Field label="Each step" hint="by itself after its time, or held until you advance it">
                    <select value={form.rolloutManual ? "manual" : "timed"} onChange={(e) => set("rolloutManual", e.target.value === "manual")} className={`${input} w-full`}>
                      <option value="timed">Advances by itself</option>
                      <option value="manual">Waits for you</option>
                    </select>
                  </Field>
                  <Field label="Browser checks first" hint="run against the new deployment's own URL before it takes requests; a failure rolls it back">
                    <select value={form.rolloutChecks ? "on" : "off"} onChange={(e) => set("rolloutChecks", e.target.value === "on")} className={`${input} w-full`}>
                      <option value="off">Off</option>
                      <option value="on">On</option>
                    </select>
                  </Field>
                </>
              )}
            </Grid>
          </Section>
        )}

        <div aria-hidden={!dirty} inert={!dirty} className={`sticky bottom-4 z-10 flex items-center justify-end gap-2 transition-opacity duration-150 ${dirty ? "opacity-100" : "pointer-events-none opacity-0"}`}>
          <span className="mr-auto text-[12px] text-muted">{pushIncomplete ? <span className="text-danger">A pushed stream needs its topic, group and a path starting with /.</span> : "Changes apply with the next deploy."}</span>
          <button className={btn} onClick={() => setForm(formOf(service))}>
            Discard
          </button>
          {env?.active && (
            <button
              className={btn}
              disabled={!dirty || !SERVICE_NAME.test(form.name) || rolloutSteps(form.rolloutSteps) === null || pushIncomplete || runner.busy !== null}
              onClick={() =>
                runner.run("settings", async () => {
                  await appsApi.update(service.id, patch);
                  return appsApi.redeploy(service.id, env.name);
                })
              }
              title="Save, then run the live image again with them (no build)"
            >
              Save and redeploy
            </button>
          )}
          <button
            className={primary}
            disabled={!dirty || !SERVICE_NAME.test(form.name) || rolloutSteps(form.rolloutSteps) === null || pushIncomplete || runner.busy !== null}
            onClick={() => runner.run("settings", () => appsApi.update(service.id, patch))}
          >
            {runner.busy === "settings" ? <span className="shimmer">Saving…</span> : "Save"}
          </button>
        </div>

        {service.run.type !== "cron" && (
          <Anchor id="sidecars">
            <SidecarsPanel service={service} runner={runner} />
          </Anchor>
        )}

        {env && (
          <Anchor id="environment" className="space-y-6">
            <InstancesPanel service={service} env={env} runner={runner} />
            <EnvironmentPanel key={env.name} service={service} env={env} runner={runner} onDeleted={onEnvDeleted} />
            {service.run.type === "web" && <ChecksPanel service={service.id} tcp={!!service.run.tcp} env={env} runner={runner} />}
            <HeartbeatsPanel service={service.id} env={env} runner={runner} />
            <PrivateNetworkPanel key={`net:${env.name}`} service={service.id} env={env.name} changed={`${env.active?.id ?? ""}:${env.state}`} runner={runner} />
            {service.run.type === "web" && <SplitPanel key={`split:${env.name}`} service={service.id} env={env} others={service.environments.map((e) => e.name).filter((n) => n !== env.name)} runner={runner} />}
          </Anchor>
        )}

        {/* The project's, not this service's: said once, where they live. */}
        <Anchor id="project">
          <section className={`${panel} flex flex-wrap items-center justify-between gap-3 px-5 py-4`}>
            <p className="text-[13px] text-muted">Notifications, log drains, spend limits and the image signing rule are {projectName}'s, shared by its services.</p>
            <Link href={`/dashboard/projects/${service.project}?place=settings&item=notifications`} className={btn}>
              {projectName}'s settings
            </Link>
          </section>
        </Anchor>

        <Anchor id="activity">
          <ActivityPanel service={service.id} />
        </Anchor>

        <Anchor id="duplicate">
          <DuplicatePanel service={service} runner={runner} />
        </Anchor>

        <Section id="danger" title="Danger zone">
          <TransferOffer service={service.id} runner={runner} />
          <div className="flex flex-wrap items-center justify-between gap-3 border-b border-line p-5">
            <p className="text-[13px] text-muted">Move it to another project: its live environments redeploy there; links, routes and roll:// references hold it here until removed.</p>
            <span className="flex gap-2">
              <select value={moveTo} onChange={(e) => setMoveTo(e.target.value)} aria-label="Project to move it to" className={`${input} w-48 text-[12px]`}>
                <option value="">Another project…</option>
                {ws.projects.filter((p) => p.id !== service.project).map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.name}
                  </option>
                ))}
              </select>
              <button
                className={btn}
                disabled={!moveTo || runner.busy !== null}
                onClick={async () => {
                  const to = ws.projects.find((p) => p.id === moveTo)?.name ?? moveTo;
                  if (await confirmAction(`Move ${service.name} to ${to}? It leaves this project's canvas for ${to}'s, and ${to}'s members reach it from then on.`, { action: "Move", danger: false }))
                    void runner.run("move", () => appsApi.move(service.id, moveTo));
                }}
              >
                Move
              </button>
            </span>
          </div>
          <div className="p-5">
            {deleting ? (
              <Confirm
                word={service.name}
                action="Delete service"
                busy={runner.busy === "delete"}
                onCancel={() => setDeleting(false)}
                onConfirm={async () => {
                  if (await runner.run("delete", () => appsApi.remove(service.id).then(() => true))) onDeleted();
                }}
              >
                Stops every environment of <span className="font-mono text-fg">{service.name}</span>: its URLs stop answering. For 48 hours it can be restored as it was from {projectName}'s settings; then its deployments, images
                {service.run.volume ? " and volume (after a last backup kept for a week)" : ""} are deleted for good.
              </Confirm>
            ) : (
              <div className="flex flex-wrap items-center justify-between gap-3">
                <p className="text-[13px] text-muted">Delete the service, its environments, deployments and images (restorable for 48 hours).</p>
                <button className={danger} onClick={() => setDeleting(true)}>
                  <Trash2 className="size-3.5" /> Delete
                </button>
              </div>
            )}
          </div>
        </Section>
      </div>
    </div>
  );
}

/** A settings section the nav can scroll to. */
/** Drops the answers roll keeps for the app (`…/cache/purge`, `roll apps purge`): some paths,
 *  some tags, or all of them. */
function CachePurge({ service, env, runner }: { service: string; env: string; runner: Runner }) {
  const [what, setWhat] = useState("");
  const [said, setSaid] = useState<string | null>(null);
  const words = what.split(/[\s,]+/).filter(Boolean);
  const body = { paths: words.filter((w) => w.startsWith("/")), tags: words.filter((w) => !w.startsWith("/")) };
  const purge = () =>
    void runner.run("purge", async () => {
      const r = await appsApi.purgeCache(service, env, { ...(body.paths.length ? { paths: body.paths } : {}), ...(body.tags.length ? { tags: body.tags } : {}) });
      setSaid(`${r.purged} kept answer${r.purged === 1 ? "" : "s"} dropped.`);
    });
  return (
    <div className="flex flex-wrap items-center justify-between gap-3 border-t border-line px-5 py-4">
      <p className="text-[13px] text-muted">{said ?? "Answers it marks cacheable (s-maxage) are kept and answered by roll. Drop some paths (/blog/* a prefix), some tags, or all of them."}</p>
      <span className="flex items-center gap-2">
        <input value={what} onChange={(e) => setWhat(e.target.value)} aria-label="Paths or tags to purge" placeholder="/blog/* product-42" className={`${input} !w-56 font-mono text-[12px]`} spellCheck={false} />
        <button type="button" className={btn} disabled={runner.busy !== null} onClick={purge}>
          {words.length ? "Purge these" : "Purge everything"}
        </button>
      </span>
    </div>
  );
}

function Anchor({ id, className, children }: { id: string; className?: string; children: ReactNode }) {
  return (
    <div id={`settings-${id}`} className={`scroll-mt-16 ${className ?? ""}`}>
      {children}
    </div>
  );
}

function Section({ id, title, children }: { id: string; title: string; children: ReactNode }) {
  return (
    <Anchor id={id}>
      <Panel title={title}>{children}</Panel>
    </Anchor>
  );
}

/** The sections, beside them on a wide screen (the one in view marked) and above them on a
 *  narrow one; the project's own panels apart, under its name. */
function SectionNav({ sections, project }: { sections: [string, string][]; project: [string, string][] }) {
  const reduced = useReducedMotion();
  const all = [...sections, ...project, ["activity", "Audit log"], ["duplicate", "Duplicate"], ["danger", "Danger zone"]] as [string, string][];
  const ids = all.map(([id]) => id).join(" ");
  const [current, setCurrent] = useState(all[0][0]);
  // Until then, the observer doesn't move the mark off a section just clicked.
  const hold = useRef(0);
  useEffect(() => {
    if (typeof IntersectionObserver === "undefined") return;
    const shown = new Set<string>();
    const order = ids.split(" ");
    const io = new IntersectionObserver(
      (entries) => {
        for (const e of entries) {
          const id = e.target.id.slice("settings-".length);
          if (e.isIntersecting) shown.add(id);
          else shown.delete(id);
        }
        const first = order.find((id) => shown.has(id));
        if (first && Date.now() > hold.current) setCurrent(first);
      },
      // The band a reader's eye is on: the top third of the screen.
      { rootMargin: "-64px 0px -60% 0px" },
    );
    for (const id of order) {
      const el = document.getElementById(`settings-${id}`);
      if (el) io.observe(el);
    }
    return () => io.disconnect();
  }, [ids]);
  const go = (id: string) => {
    document.getElementById(`settings-${id}`)?.scrollIntoView({ behavior: reduced ? "auto" : "smooth", block: "start" });
    hold.current = Date.now() + 1000;
    setCurrent(id);
  };
  // A section the form no longer has (the type changed) hands the mark to the first.
  const marked = all.some(([id]) => id === current) ? current : all[0][0];
  const link = ([id, label]: [string, string]) => (
    <li key={id} className="shrink-0">
      <a
        href={`#settings-${id}`}
        aria-current={marked === id ? "location" : undefined}
        onClick={(e) => {
          e.preventDefault();
          go(id);
        }}
        className={`block whitespace-nowrap rounded-md px-2 py-1 text-[13px] transition-colors duration-150 ${marked === id ? "bg-fg/[0.05] text-fg" : "text-muted hover:text-fg"}`}
      >
        {label}
      </a>
    </li>
  );
  return (
    // One row that scrolls sideways on a phone; a column beside the sections on a wide screen.
    <nav aria-label="Settings sections" className="scroll-fade-x -mx-4 mb-6 flex gap-1 overflow-x-auto px-4 pb-1 lg:sticky lg:top-16 lg:mx-0 lg:mb-0 lg:block lg:self-start lg:overflow-visible lg:p-0">
      <ul className="contents lg:flex lg:flex-col lg:gap-0.5">{sections.map(link)}</ul>
      <p className="mt-3 hidden px-2 text-[11px] text-subtle lg:block">The project</p>
      <ul className="contents lg:mt-0.5 lg:flex lg:flex-col lg:gap-0.5">{project.map(link)}</ul>
      <ul className="contents lg:mt-3 lg:flex lg:flex-col lg:gap-0.5">
        {link(["activity", "Audit log"])}
        {link(["duplicate", "Duplicate"])}
        {link(["danger", "Danger zone"])}
      </ul>
    </nav>
  );
}

/** What the size costs: an instance's hour at its limits (CPU is metered as used, so this is
 *  the most), and the month the minimum kept up costs. */
function Estimate({ prices, cpu, memoryMb, min }: { prices: Prices; cpu: number; memoryMb: number; min: number }) {
  const hour = (cpu * prices.cpu_second + (memoryMb / 1024) * prices.gb_second) * 3600;
  const month = hour * 730 * min;
  const usd = (v: number) => (v < 0.01 ? `$${v.toFixed(4)}` : `$${v.toFixed(2)}`);
  return (
    <div className="flex flex-col justify-end gap-1 text-[11px] text-subtle sm:col-span-2 lg:col-span-1">
      <span>
        At most <span className="font-mono text-muted">{usd(hour)}</span> an hour per running instance
      </span>
      <span>
        {min > 0 ? (
          <>
            {min} kept up: about <span className="font-mono text-muted">{usd(month)}</span> a month, before traffic
          </>
        ) : (
          "Scales to zero: nothing while it's asleep"
        )}
      </span>
    </div>
  );
}

const Grid = ({ children }: { children: ReactNode }) => <div className="grid gap-x-3 gap-y-4 p-5 sm:grid-cols-2 lg:grid-cols-3">{children}</div>;

/** A private Git repository's login (GitLab's deploy token, Bitbucket's app password, an access
 *  token): write-only, and sent only to the source URL's host. */
function GitLogin({ service, runner }: { service: Service; runner: Runner }) {
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [fromSecret, setFromSecret] = useState(false);
  const l = service.git_login;
  return (
    <div className="border-t border-line px-5 py-4">
      <p className="text-[13px] font-medium">Private repository</p>
      {l ? (
        <div className="mt-2 flex flex-wrap items-center gap-3 text-[13px] text-muted">
          <span>
            Fetches as <span className="font-mono text-fg">{l.username}</span> from <span className="font-mono text-fg">{l.host}</span>
            {l.secret && (
              <>
                , its token the project's secret <span className="font-mono text-fg">{l.secret}</span>
              </>
            )}
          </span>
          <button
            type="button"
            className={btn}
            disabled={runner.busy !== null}
            onClick={async () => {
              if (await confirmAction(`Remove the Git login? The next build can't clone a private repository until another is set.`, { action: "Remove" })) void runner.run("git-login", () => appsApi.deleteGitLogin(service.id));
            }}
          >
            Remove
          </button>
        </div>
      ) : (
        <form
          className="mt-2 flex flex-wrap items-end gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            void runner.run("git-login", () => appsApi.putGitLogin(service.id, fromSecret ? { username, secret: password } : { username, password })).then((ok) => {
              if (ok) {
                setUsername("");
                setPassword("");
              }
            });
          }}
        >
          <input value={username} onChange={(e) => setUsername(e.target.value)} placeholder="username" aria-label="Git username" autoComplete="off" spellCheck={false} className={`${input} w-44 font-mono text-[12px]`} />
          <input
            value={password}
            onChange={(e) => setPassword(e.target.value)}
            type={fromSecret ? "text" : "password"}
            placeholder={fromSecret ? "the secret's name, GIT_TOKEN" : "token or app password"}
            aria-label={fromSecret ? "Secret name" : "Git token"}
            autoComplete="new-password"
            spellCheck={false}
            className={`${input} w-56 font-mono text-[12px]`}
          />
          <label className="flex items-center gap-1.5 text-[12px] text-muted">
            <input type="checkbox" checked={fromSecret} onChange={(e) => setFromSecret(e.target.checked)} />
            from a roll secret
          </label>
          <button type="submit" className={primary} disabled={!username || !password || runner.busy !== null}>
            Save login
          </button>
          <span className="text-[12px] text-subtle">Sealed, or read from that roll secret at each fetch; sent only to this repository's host.</span>
        </form>
      )}
    </div>
  );
}

/** roll's GitHub App for a Git URL service: fetches with its installation's tokens and commit
 *  statuses on deploys. Connecting is the operator's (installations span tenants). */
function GitHubApp({ service, runner }: { service: Service; runner: Runner }) {
  const g = service.github;
  return (
    <div className="flex flex-wrap items-center justify-between gap-3 border-t border-line px-5 py-4">
      <div>
        <p className="text-[13px] font-medium">GitHub App</p>
        <p className="mt-1 text-[12px] text-muted">
          {g ? (
            <>
              Connected to <span className="font-mono text-fg">{g.repo}</span>: fetches with its installation's short-lived tokens, and deploys show as commit statuses.
            </>
          ) : (
            "On GitHub, roll's App can fetch this repository (a private one too) and show deploys as commit statuses. Connecting is the operator's."
          )}
        </p>
      </div>
      <button type="button" className={btn} disabled={runner.busy !== null} onClick={() => void runner.run("github", () => (g ? appsApi.disconnectGitHub(service.id) : appsApi.connectGitHub(service.id)))}>
        {g ? "Disconnect" : "Connect"}
      </button>
    </div>
  );
}

/** A private registry's login for the image: write-only (the password never comes back). */
function RegistryLogin({ service, runner }: { service: Service; runner: Runner }) {
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const r = service.registry;
  return (
    <div className="border-t border-line px-5 py-4">
      <p className="text-[13px] font-medium">Private registry</p>
      {r ? (
        <div className="mt-2 flex flex-wrap items-center gap-3 text-[13px] text-muted">
          <span>
            Pulls as <span className="font-mono text-fg">{r.username}</span> at <span className="font-mono text-fg">{r.server}</span>
          </span>
          <button
            type="button"
            className={btn}
            disabled={runner.busy !== null}
            onClick={async () => {
              if (await confirmAction(`Remove the registry login for ${r.server}? A deploy or a new instance can't pull a private image from it until another is set.`, { action: "Remove" })) void runner.run("registry", () => appsApi.deleteRegistry(service.id));
            }}
          >
            Remove
          </button>
        </div>
      ) : (
        <form
          className="mt-2 flex flex-wrap items-end gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            void runner.run("registry", () => appsApi.putRegistry(service.id, { username, password })).then((ok) => {
              if (ok) {
                setUsername("");
                setPassword("");
              }
            });
          }}
        >
          <input value={username} onChange={(e) => setUsername(e.target.value)} placeholder="username" aria-label="Registry username" autoComplete="off" spellCheck={false} className={`${input} w-44 font-mono text-[12px]`} />
          <input value={password} onChange={(e) => setPassword(e.target.value)} type="password" placeholder="password or token" aria-label="Registry password" autoComplete="new-password" className={`${input} w-56 font-mono text-[12px]`} />
          <button type="submit" className={primary} disabled={!username || !password || runner.busy !== null}>
            Save login
          </button>
          <span className="text-[12px] text-subtle">Sealed; only pulls use it.</span>
        </form>
      )}
    </div>
  );
}

/** Each push rule as it stands on the service's owner: how far behind, delivered, failing. */
function PushStatus({ service, envs }: { service: string; envs: string[] }) {
  const [states, setStates] = useState<PushState[] | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  const [retries, setRetries] = useState(0);
  const key = envs.join(",");
  useEffect(() => {
    let live = true;
    const load = () =>
      Promise.all(envs.map((e) => appsApi.pushStates(service, e))).then(
        (all) => {
          if (!live) return;
          setStates(all.flat());
          setFailed(null);
        },
        (e: unknown) => live && setFailed(message(e)),
      );
    void load();
    const t = setInterval(() => shown() && load(), 15000);
    return () => {
      live = false;
      clearInterval(t);
    };
  }, [service, key, retries]); // eslint-disable-line react-hooks/exhaustive-deps
  if (failed) return <LoadError what="how its pushes stand" error={failed} onRetry={() => setRetries((n) => n + 1)} className="col-span-full" />;
  if (!states?.length) return null;
  const now = Date.now();
  return (
    <ul className="col-span-full space-y-1 text-[12px]" aria-label="Pushes">
      {states.map((s) => (
        <li key={`${s.stream}/${s.topic}/${s.group}`} className="text-muted">
          <span className="font-mono text-fg">{s.topic}</span> → <span className="font-mono">{s.path}</span>
          {s.off ? (
            <span className="text-subtle"> · off: {s.off}</span>
          ) : (
            <>
              {s.lag != null && <span> · {s.lag.toLocaleString()} behind</span>}
              <span> · {s.delivered.toLocaleString()} delivered</span>
              {s.last_delivered_at && <span> {since(s.last_delivered_at, now)}</span>}
              {s.dead_lettered > 0 && <span> · {s.dead_lettered.toLocaleString()} dead-lettered</span>}
              {s.failing_since && <span className="text-danger"> · failing since {since(s.failing_since, now)}: {s.last_error}</span>}
            </>
          )}
        </li>
      ))}
    </ul>
  );
}
