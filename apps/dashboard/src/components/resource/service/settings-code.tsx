import { useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { Link } from "@/components/link";
import { useSession } from "@/lib/accounts-session";
import { appsApi, type Reset, type Run, type ServiceType, type Source as From } from "@/lib/apps-api";
import { Choice, Folded, Setting } from "../settings";
import { oftenOf } from "../tasks/words";
import { goingSaid, USUAL } from "./backups-model";
import { neverComes, wrongTimes, wrongZone } from "./jobs-model";
import { rebuildsOf } from "./model";
import type { Settings } from "./settings-save";
import { Count, Field, InPlace, Is, Names, OneOf, Text, Toggle } from "./settings-parts";
import { Besides } from "./settings-work";
import { from } from "./words";

type Props = { s: Settings };
const NOW: Record<From["kind"], string> = { repo: "Repository", git: "Git address", image: "Image", upload: "Files" };
const REPO = /^[\w.-]+\/[\w.-]+$/;

export function Source({ s }: Props) {
  const { service, may } = s;
  const [changing, change] = useState(false);
  const { source } = service;
  const code = source.kind === "repo" || source.kind === "git" ? source : undefined;
  return (
    <>
      <Setting
        name={NOW[source.kind]}
        hint={service.source_unreadable && "It's private or gone now, so nothing new is built. Ask its owner for access, or connect another."}
        control={
          <>
            {source.kind === "repo" ? (
              <Link className="ap-is ap-goes" data-code href={"/" + source.repo}>
                {source.repo}
              </Link>
            ) : (
              <Is code={source.kind !== "upload"}>{from(service)}</Is>
            )}
            {may.service && !changing && (
              <>
                {service.source_unreadable && (
                  <button type="button" className="ls-button" onClick={() => s.desk.press({ do: "keep" })}>
                    Keep using it
                  </button>
                )}
                <button type="button" className="ls-button" onClick={() => change(true)}>
                  Change
                </button>
              </>
            )}
          </>
        }
      >
        {changing && <Change s={s} close={() => change(false)} />}
      </Setting>
      {code && <Text name="Folder" hint="Where the app is, when it isn't at the top." may={may.service} value={code.root} none="The whole repository" save={(root) => s.source({ ...code, root: root ?? undefined })} />}
      {source.kind === "image" && <Login s={s} has={service.registry && { at: service.registry.server, as: service.registry.username }} put={(username, password) => appsApi.putRegistry(service.id, { username, password })} drop={() => appsApi.deleteRegistry(service.id)} />}
      {source.kind === "git" && (
        <>
          <Login
            s={s}
            has={service.git_login && { at: service.git_login.host, as: service.git_login.username, secret: service.git_login.secret }}
            put={(username, password) => appsApi.putGitLogin(service.id, { username, password })}
            named={(username, secret) => appsApi.putGitLogin(service.id, { username, secret })}
            drop={() => appsApi.deleteGitLogin(service.id)}
          />
          <OnGitHub s={s} url={source.url} />
        </>
      )}
      {code && (
        <Folded title="Submodules and large files">
          <Toggle name="Get its submodules" may={may.service} on={!!service.build.submodules} set={(on) => s.build({ submodules: on || null })} />
          {service.build.submodules && code.kind === "repo" && (
            <Names name="Private ones may come from" may={may.service} all={service.build.submodule_repos ?? []} add="Add a repository" example="acme/shared" wrong={(v) => (REPO.test(v) ? undefined : "Write it as owner/name")} set={(all) => s.build({ submodule_repos: all.length ? all : null })} />
          )}
          {code.kind === "git" && <Toggle name="Get large files" hint="What Git LFS keeps beside the code. Without it, the build finds a note in their place." may={may.service} on={!!service.build.lfs} set={(on) => s.build({ lfs: on || null })} />}
        </Folded>
      )}
    </>
  );
}

/** roll's GitHub app is installed for many people's accounts, so only roll's own admins tie it to a service. */
function OnGitHub({ s: { service, act }, url }: Props & { url: string }) {
  const session = useSession();
  const at = service.github?.repo;
  const may = session.status === "anonymous" || (session.status === "signed_in" && !!session.user.admin);
  if (!at && !(may && /^https:\/\/[^/]*github/i.test(url))) return null;
  const connect = () => act(() => appsApi.connectGitHub(service.id), "It reads its code through GitHub now", `Connect ${service.name} to GitHub`);
  const leave = async () => {
    if (await confirmAction(`Disconnect ${at}? If it's private, the next deploy can't read it.`, { danger: true })) await act(() => appsApi.disconnectGitHub(service.id), `${at} is disconnected`, `Disconnect ${service.name} from GitHub`);
  };
  return (
    <Setting
      name="GitHub"
      hint={at ? "Private code is read through roll's GitHub app, and each deploy shows on its commit." : "Through roll's GitHub app it can read private code, and each deploy shows on its commit."}
      control={
        <>
          {at && <Is code>{at}</Is>}
          {may && (
            <button type="button" className="ls-button" onClick={() => void (at ? leave() : connect())}>
              {at ? "Disconnect" : "Connect"}
            </button>
          )}
        </>
      }
    />
  );
}

const KIND = [["repo", "roll code"], ["git", "Git address"], ["image", "Image"], ["upload", "roll up"]] as const;
const FIELD: Partial<Record<From["kind"], { example: string; right: RegExp; wrong: string }>> = {
  repo: { example: "acme/shop", right: REPO, wrong: "Write it as owner/name" },
  git: { example: "https://github.com/acme/shop", right: /^https:\/\/\S+\.\S+\/\S+$/, wrong: "It starts with https:// and ends with the repository" },
  image: { example: "ghcr.io/acme/api:latest", right: /^\S+$/, wrong: "An image has no spaces" },
};
/** Somewhere else to take it from. What stops working with it is said before it's changed. */
function Change({ s, close }: Props & { close: () => void }) {
  const { source, registry, git_login, github } = s.service;
  const [kind, setKind] = useState<From["kind"]>(source.kind);
  const field = FIELD[kind];
  const lost = registry ? "the login for " + registry.server : git_login ? "the login for " + git_login.host : github && "the connection to GitHub";
  return (
    <InPlace
      verb="Use it"
      close={close}
      under={
        <>
          What's live stays until the next deploy.{kind === "upload" && " That's the next time somebody sends its folder."}
          {lost && ` It forgets ${lost}.`}
        </>
      }
      save={(said) => {
        const v = said("from");
        if (field && !field.right.test(v)) return field.wrong;
        s.source(kind === "repo" ? { kind, repo: v } : kind === "git" ? { kind, url: v } : kind === "image" ? { kind, image: v } : { kind }, "The next deploy comes from there");
      }}
    >
      <Choice label="Where it comes from" value={kind} options={KIND} onChange={setKind} />
      {field && <Field key={kind} name="from" says={field.example} aria-label={NOW[kind]} autoFocus wide />}
    </InPlace>
  );
}

type LoginProps = Props & {
  has: { at: string; as: string; secret?: string } | null;
  put: (username: string, password: string) => Promise<unknown>;
  /** With a password kept in Secrets, by its name there. */
  named?: (username: string, secret: string) => Promise<unknown>;
  drop: () => Promise<unknown>;
};
/** For what isn't public. A password goes in and never comes back. */
function Login({ s, has, put, named, drop }: LoginProps) {
  const [open, setOpen] = useState(false);
  const [by, setBy] = useState<"typed" | "named">("typed");
  const may = s.may.service;
  const remove = async () => {
    if (await confirmAction(`Remove the login for ${has!.at}? The next deploy can't read anything private there until there's another.`, { action: "Remove" })) s.act(drop, "The login is removed", `Remove the login for ${has!.at}`);
  };
  return (
    <Setting
      name="Login"
      hint={has ? <>For {has.at}{has.secret && <>, with the secret <code>{has.secret}</code></>}</> : "Only for what isn't public."}
      control={
        has ? (
          <>
            <Is code>{has.as}</Is>
            {may && (
              <button type="button" className="ls-button" onClick={remove}>
                Remove
              </button>
            )}
          </>
        ) : may ? (
          !open && (
            <button type="button" className="ls-button" onClick={() => setOpen(true)}>
              Add a login
            </button>
          )
        ) : (
          <Is>None</Is>
        )
      }
    >
      {open && !has && (
        <InPlace
          verb="Save"
          close={() => setOpen(false)}
          save={(said) => {
            const [user, pass] = [said("user"), said("pass")];
            if (!user || !pass) return "It needs both";
            s.act(() => (by === "named" ? named!(user, pass) : put(user, pass)), "It logs in as " + user, `Change the login ${s.service.name} reads with`);
          }}
        >
          {named && <Choice label="Its password" value={by} options={[["typed", "Type it"], ["named", "From Secrets"]]} onChange={setBy} />}
          <Field name="user" says="User name" autoFocus />
          <Field key={by} name="pass" says={by === "typed" ? "Password or token" : "The secret's name"} type={by === "typed" ? "password" : "text"} autoComplete="new-password" />
        </InPlace>
      )}
    </Setting>
  );
}

const BUILDERS = [["auto", "Found by roll"], ["dockerfile", "Dockerfile"], ["buildpacks", "Buildpacks"], ["functions", "Functions"]] as const;
const MACHINES = [["small", "2 CPU, 4 GB"], ["medium", "4 CPU, 8 GB"], ["large", "8 CPU, 16 GB"]] as const;
const orNull = (all: string[]) => (all.length ? all : null);

export function Build({ s }: Props) {
  const { service, may, build, desk } = s;
  const b = service.build;
  const deploys = desk.app.deploys.value ?? [];
  const live = deploys.find((d) => d.status === "active") ?? deploys[0];
  // What the last build found out by itself, unless it was told so then.
  const told = new Set(rebuildsOf(desk.app.events.value ?? [], live?.created_at ?? 0).map((c) => c.key));
  const found = (key: "install" | "build") => (live?.plan?.provider === "dockerfile" ? "The Dockerfile's" : (!told.has("build." + key) && !told.has("build.builder") && live?.plan?.[key]) || "Found by roll");
  const command = (key: "install" | "build", name: string) => <Text name={name} may={may.service} value={b[key]} none={found(key)} save={(v) => build({ [key]: v })} />;
  const watch = b.watch ?? [];
  return (
    <>
      <OneOf name="How it's built" hint={b.builder === "auto" ? (live?.plan ? `roll found ${sayPlan(live.plan)}.` : "roll reads the code and finds out.") : undefined} may={may.service} value={b.builder} options={BUILDERS} set={(builder) => build({ builder })} />
      {b.builder === "dockerfile" && (
        <>
          <Text name="Dockerfile" may={may.service} value={b.dockerfile} none="Dockerfile" save={(dockerfile) => build({ dockerfile })} />
          <Text name="Stage" hint="Which part of the Dockerfile is what runs." may={may.service} value={b.target} none="The last one" save={(target) => build({ target })} />
        </>
      )}
      {b.builder === "buildpacks" && (
        <>
          <Text name="Builder image" may={may.service} value={b.builder_image} none="heroku/builder:24" save={(builder_image) => build({ builder_image })} />
          <Text name="Runs on" may={may.service} value={b.run_image} none="The builder's own" save={(run_image) => build({ run_image })} />
        </>
      )}
      {b.builder === "auto" && (
        <>
          {command("install", "Install command")}
          {command("build", "Build command")}
          <Text name="Output folder" hint="For a site that's only files. They're served without an instance." may={may.service} value={b.output} none="None" save={(output) => build({ output })} />
        </>
      )}
      <Folded title="More for the build">
        <Names name="Only build when these change" hint="A push that changes nothing here doesn't deploy." may={may.service} all={watch} add="Add a path" example="apps/api/**" set={(all) => build({ watch: orNull(all) })} />
        {b.builder === "auto" && <Names name="System packages" hint="Installed before the app is built." may={may.service} all={b.packages ?? []} add="Add a package" example="ffmpeg" wrong={(v) => (/^[a-z0-9][a-z0-9.+_-]*$/.test(v) ? undefined : "A package's name, as apt has it")} set={(all) => build({ packages: orNull(all) })} />}
        {b.builder === "auto" && <Text name="Start command in the image" hint="What the image starts by itself. The one under Start goes before it." may={may.service} value={b.start} none="Found by roll" save={(start) => build({ start })} />}
        <OneOf name="Build machine" hint="A bigger one is faster, and its minutes count for more." may={may.service} value={b.size ?? "small"} options={MACHINES} set={(size) => build({ size: size === "small" ? null : size })} />
        <Count name="Give up after" may={may.service} value={b.timeout_s && Math.round(b.timeout_s / 60)} unit="minutes" none="The usual" most={360} set={(n, say) => build({ timeout_s: n && n * 60 }, say)} />
        <Toggle name="One page for every address" hint="A site that finds its own way from index.html." may={may.service} on={!!b.spa} set={(on) => build({ spa: on || null })} />
        <Toggle name="Trace it without code" hint="Adds OpenTelemetry's agent for Node, Python, Java or .NET. It starts where tracing is on." may={may.service} on={!!b.otel} set={(on) => build({ otel: on || null })} />
      </Folded>
    </>
  );
}
const PROVIDER: Record<string, string> = { node: "Node.js", dotnet: ".NET", php: "PHP", static: "a site of files", dockerfile: "a Dockerfile", shell: "a script", functions: "functions", buildpacks: "buildpacks" };
const FRAMEWORK: Record<string, string> = { next: "Next.js", sveltekit: "SvelteKit", nestjs: "NestJS", fastapi: "FastAPI", "react-router": "React Router", "tanstack-start": "TanStack Start" };
const cap = (v: string) => v[0].toUpperCase() + v.slice(1);
const sayPlan = (p: { provider: string; framework: string | null }) => (p.framework ? (FRAMEWORK[p.framework] ?? cap(p.framework)) : (PROVIDER[p.provider] ?? cap(p.provider)));

const KINDS = [["web", "Answers requests"], ["worker", "Works in the background"], ["cron", "Runs on a schedule"]] as const;
const TALKS = [["http", "HTTP"], ["h2c", "HTTP/2, for gRPC"], ["tcp", "TCP"], ["udp", "UDP"]] as const;
const RESTARTS = [["always", "Start it again"], ["on_failure", "Only when it failed"], ["never", "Leave it"]] as const;
const HOURS = [[0, "Never"], [6, "Every 6 hours"], [24, "Every day"], [72, "Every 3 days"], [168, "Every week"]] as const;
/** What only one of them has, which the others refuse. */
const ONLY: Record<ServiceType, readonly (keyof Run)[]> = {
  web: ["tcp", "udp", "h2c", "health_path", "health_grpc", "affinity", "cpu_target", "memory_target", "busy_cpu", "latency_target_ms", "queue_s", "push", "rollout"],
  worker: ["health_command", "restart", "restart_tries", "scale"],
  cron: ["schedule", "timezone", "retries", "timeout_s"],
};
const HTTP: readonly (keyof Run)[] = ["health_path", "health_grpc", "affinity", "rollout"];
const without = (r: Run, keys: readonly (keyof Run)[]) => Object.fromEntries(keys.filter((k) => r[k] !== undefined).map((k) => [k, null])) as Reset<Run>;

export function Start({ s }: Props) {
  const { service, may, start, desk } = s;
  const r = service.run;
  const plan = desk.app.deploys.value?.find((d) => d.status === "active")?.plan;
  const talks = r.udp ? "udp" : r.tcp ? "tcp" : r.h2c ? "h2c" : "http";
  const become = async (type: ServiceType) => {
    if (r.type === "web" && !(await confirmAction(`Stop answering requests? From the next deploy ${service.name} has no address, and whoever opens one of its domains gets nothing.`, { action: "Change it", danger: true }))) return;
    start({ type, ...without(r, ONLY[r.type]), ...(type === "worker" && !r.min_instances && { min_instances: 1 }), ...(type === "cron" && { schedule: "0 4 * * *", ...without(r, ["restart_every_h"]) }) });
  };
  return (
    <>
      <OneOf name="What it does" may={may.service} value={r.type} options={KINDS} set={(type) => void become(type)} />
      {r.type === "cron" && (
        <>
          <Text name="Schedule" hint={r.schedule ? (neverComes(r.schedule) ? "It never runs: no date is like that." : oftenOf(r.schedule, r.timezone)) : "Minute, hour, day, month and day of the week."} may={may.service} value={r.schedule} none="0 4 * * *" wrong={wrongTimes} save={(schedule) => schedule && start({ schedule })} />
          <Text name="Time zone" may={may.service} value={r.timezone} none="UTC" wrong={wrongZone} save={(timezone) => start({ timezone })} />
          <Count name="Try again when it fails" may={may.service} value={r.retries || undefined} unit="times" none="Never" most={5} set={(retries, say) => start({ retries }, say)} />
        </>
      )}
      <Text name="Start command" may={may.service} value={r.start} none={service.build.start ?? plan?.start ?? "The image's own"} save={(v) => start({ start: v })} />
      {r.type === "web" && (
        <>
          <Count name="Port" hint="Where it listens. It's told in PORT." may={may.service} value={r.port} unit="" none="Found by roll" most={65535} set={(port, say) => start({ port }, say)} />
          <OneOf name="It speaks" hint={r.tcp || r.udp ? "Each environment has a port of its own, and no domains." : undefined} may={may.service} value={talks} options={TALKS} set={(t) => start({ ...(t !== "http" && t !== "h2c" && without(r, HTTP)), ...without(r, ["h2c", "tcp", "udp"]), ...(t !== "http" && { [t]: true }) })} />
          <Toggle name="Anyone can reach it" hint={r.public === false ? "Only the project's other apps do, by its name." : undefined} may={may.service} on={r.public !== false} set={(on) => start({ public: on ? null : false }, on ? "It gets an address with the next deploy" : "It loses its address with the next deploy")} />
        </>
      )}
      <Text name="Before each deploy" hint="A command that runs first, such as a migration. If it fails, what's live stays." may={may.service} value={r.pre_deploy} none="Nothing" save={(pre_deploy) => start({ pre_deploy })} />
      <Folded title="More about running">
        {r.type === "worker" && (
          <>
            <OneOf name="When it ends by itself" may={may.service} value={r.restart ?? "always"} options={RESTARTS} set={(v) => start({ restart: v === "always" ? null : v, ...(v !== "on_failure" && { restart_tries: null }) })} />
            {r.restart === "on_failure" && <Count name="At most" may={may.service} value={r.restart_tries} unit="times" none="10" most={100} set={(restart_tries, say) => start({ restart_tries }, say)} />}
          </>
        )}
        {r.type !== "cron" && <OneOf name="A fresh instance" hint="Replaces each one at that age, one after the other. It helps with a slow leak." may={may.service} value={r.restart_every_h ?? 0} options={r.restart_every_h && !HOURS.some(([h]) => h === r.restart_every_h) ? [...HOURS, [r.restart_every_h, `Every ${r.restart_every_h} hours`]] : HOURS} set={(h) => start({ restart_every_h: h || null })} />}
        {r.type !== "worker" && <Count name={r.type === "web" ? "A request may take" : "A run may take"} may={may.service} value={r.timeout_s} unit="seconds" none={r.type === "web" ? "300 seconds" : "The usual"} most={r.type === "web" ? 3600 : 86_400} set={(timeout_s, say) => start({ timeout_s }, say)} />}
        {r.type === "web" && !r.tcp && !r.udp && <Toggle name="Keep each visitor on one instance" hint="With a cookie, for as long as that instance is up." may={may.service} on={!!r.affinity} set={(on) => start({ affinity: on || null })} />}
        {!r.volume && <Disk s={s} />}
        <Text name="In a new preview" hint="A command that runs once, to fill its database." may={may.service} value={r.preview_seed} none="Nothing" save={(preview_seed) => start({ preview_seed })} />
        <Text name="Before a preview goes" hint="A command that cleans up what it made elsewhere." may={may.service} value={r.teardown} none="Nothing" save={(teardown) => start({ teardown })} />
        <Names name="Who trusts its identity" hint="A cloud that lets it in without a key: its instances read a token for it at ROLL_OIDC_URL." may={may.service} most={5} all={r.oidc_audiences ?? []} add="Add an audience" example="sts.amazonaws.com" set={(all) => start({ oidc_audiences: orNull(all) })} />
      </Folded>
      {r.type !== "cron" && !r.udp && <Besides s={s} />}
    </>
  );
}

const EVERY = [[24, "Every day"], [12, "Every 12 hours"], [6, "Every 6 hours"], [1, "Every hour"], [168, "Every week"], [0, "Only by hand"]] as const;
/** Files that stay when an instance goes. A section of its own once there is one. */
export function Disk({ s }: Props) {
  const { service, may, start } = s;
  const [adding, add] = useState(false);
  const { volume, max_instances } = service.run;
  const put = (now: Partial<NonNullable<Run["volume"]>>, say?: string, gone?: boolean) => start({ volume: { ...volume!, ...now } }, say, gone);
  if (!volume)
    return (
      <Setting name="Disk" hint="Files that stay when an instance is replaced." control={may.service ? !adding && <button type="button" className="ls-button" onClick={() => add(true)}>Add a disk</button> : <Is>None</Is>}>
        {adding && (
          <InPlace
            close={() => add(false)}
            under={max_instances > 1 && `Only one instance can write to it, so there will be one instead of up to ${max_instances}, and a deploy has a short gap.`}
            save={(said) => {
              const mount = said("mount");
              if (!/^\/[^\s/]/.test(mount)) return "A path such as /data";
              start({ volume: { mount, size_gb: 1 }, ...(max_instances > 1 && { max_instances: 1 }) }, "It has a disk from the next deploy");
            }}
          >
            <Field name="mount" says="Where it's found" defaultValue="/data" autoFocus />
          </InPlace>
        )}
      </Setting>
    );
  const { every_hours, keep } = volume.backups ?? USUAL;
  /** Fewer, or sooner one after the other: the older ones go with the next ones, in every environment, and nothing brings them back. */
  const backed = async (to: typeof USUAL, say?: string) => {
    const fewer = to.keep < keep;
    const shorter = fewer || (to.every_hours > 0 && (!every_hours || to.every_hours < every_hours));
    const there = shorter ? service.environments.filter((e) => !e.ephemeral).map((e) => e.name) : [];
    const goes = goingSaid(await Promise.all(there.map(async (e) => ({ env: e, backups: await appsApi.backups(service.id, e).catch(() => undefined) }))), to, fewer, Date.now());
    if (goes && !(await confirmAction(goes, { action: to.keep < keep ? `Keep ${to.keep}` : "Change it", danger: true }))) return false;
    put({ backups: to }, say, !!goes);
  };
  return (
    <>
      <Setting name="Where it's found" hint={volume.shared ? "Every instance writes to it." : "One instance writes to it, so there's never a second."} control={<Is code>{volume.mount}</Is>} />
      <Count name="How big" may={may.service} value={volume.size_gb} unit="GB" most={500} set={(size_gb, say) => put({ size_gb: size_gb! }, say)} />
      <Toggle name="Shared by all instances" hint="They all write to the same files. Not for SQLite." may={may.service} on={!!volume.shared} set={(on) => start({ volume: { ...volume, shared: on || undefined }, ...(!on && max_instances > 1 && { max_instances: 1 }) })} />
      <OneOf name="Backed up" may={may.service} value={every_hours} options={EVERY} set={(h) => void backed({ every_hours: h, keep })} />
      <Count name="Backups kept" may={may.service} value={keep} unit="" most={90} set={(n, say) => backed({ every_hours, keep: n! }, say)} />
      <Setting
        name="Its backups"
        hint="What's kept, and putting it back."
        control={
          <button type="button" className="ls-button" onClick={() => s.desk.visit("backups")}>
            Open them
          </button>
        }
      />
      {may.service && (
        <Setting
          name="Take the disk away"
          hint="From the next deploy the app doesn't have its files."
          control={
            <button type="button"
              className="ls-button"
              data-danger
              onClick={async () => {
                if (await confirmAction(`Take the disk away from ${service.name}? From the next deploy it starts without the files in ${volume.mount}.`, { action: "Take it away", danger: true })) start({ volume: null }, "It has no disk from the next deploy");
              }}
            >
              Take it away
            </button>
          }
        />
      )}
    </>
  );
}

export function Health({ s }: Props) {
  const { service, may, start } = s;
  const r = service.run;
  const http = r.type === "web" && !r.tcp && !r.udp;
  return (
    <>
      {http && r.h2c && <Toggle name="Ask it the gRPC way" hint="It says SERVING when it's ready." may={may.service} on={r.health_grpc !== undefined} set={(on) => start({ health_grpc: on ? "" : null })} />}
      {http && r.health_grpc !== undefined && <Text name="Which gRPC service" may={may.service} value={r.health_grpc} none="The whole server" save={(v) => start({ health_grpc: v ?? "" })} />}
      {http && r.health_grpc === undefined && <Text name="Path to ask" hint="A new version gets visitors once this answers, and an instance that stops answering is replaced." may={may.service} value={r.health_path} none="Only that its port is open" wrong={(v) => (v.startsWith("/") ? undefined : "It starts with /")} save={(health_path) => start({ health_path })} />}
      {r.type === "worker" && <Text name="Command to ask" hint="Runs in each instance. When it fails again and again, the instance is replaced." may={may.service} value={r.health_command} none="None" save={(health_command) => start({ health_command })} />}
      <Count name="Time to start" hint="A new version that isn't ready by then doesn't go live." may={may.service} value={r.health_timeout_s} unit="seconds" none="60 seconds" most={900} set={(health_timeout_s, say) => start({ health_timeout_s }, say)} />
      <Folded title="More about health">
        <Count name="Asked every" may={may.service} value={r.health_every_s} unit="seconds" none="10 seconds" least={2} most={300} set={(health_every_s, say) => start({ health_every_s }, say)} />
        <Count name="Replaced after" hint="Times in a row it didn't answer." may={may.service} value={r.health_failures} unit="times" none="3 times" most={10} set={(health_failures, say) => start({ health_failures }, say)} />
        <Count name="Time to finish" hint="What an old instance gets for its last requests before it's stopped." may={may.service} value={r.drain_s} unit="seconds" none="30 seconds" most={300} set={(drain_s, say) => start({ drain_s }, say)} />
      </Folded>
    </>
  );
}
