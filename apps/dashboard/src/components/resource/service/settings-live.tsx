import { confirmAction } from "@/components/confirm-dialog";
import type { Freeze, Run } from "@/lib/apps-api";
import { useWorkspace } from "@/lib/workspace-store";
import { AskAdmins } from "../people";
import { Folded, Line, Lines, Setting } from "../settings";
import type { Desk } from "./desk";
import type { Settings } from "./settings-save";
import { AddHours, Count, Either, Is, Names, OneOf, sayHours, Text, Toggle } from "./settings-parts";
import { envName, stamp } from "./words";

type Props = { s: Settings };

/** What puts a new version into this environment, and who has a say. */
export function Deploys({ s }: Props) {
  const { service, env, may, put } = s;
  const { kind } = service.source;
  const code = kind === "repo" || kind === "git";
  const own = { may: may.deploy };
  const at = service.source.kind === "git" ? (URL.parse(service.source.url)?.hostname ?? "") : "";
  /** Whether its host tells roll how a commit's checks went. */
  const reads = kind === "repo" || !!service.github || (!!service.git_login && /^(gitlab\.|bitbucket\.org$)/.test(at));
  const holds = !!env.held || !!env.held_after;
  return (
    <>
      {code && (
        <>
          <Text {...own} name="Branch" value={env.branch ?? undefined} none={kind === "repo" ? "None, only when asked" : "The main one"} hint={env.branch || kind === "git" ? undefined : "It deploys when somebody presses Deploy."} save={(branch) => put({ branch }, branch ? `${envName(env.name)} follows ${branch}` : "Pushes don't deploy")} />
          <Either
            {...own}
            name="A push"
            hint={holds ? "It's built, and waits until somebody puts it live." : env.wait_for_ci ? "Goes live once its checks pass." : "Goes live as soon as it's built."}
            value={holds ? "held" : "live"}
            options={[["live", "Goes live"], ["held", "Waits for a yes"]]}
            set={(v) => put({ held: v === "held" }, v === "held" ? "Pushes wait for a yes" : "Pushes go live", { was: { held: holds }, shown: { held: v === "held", held_after: undefined } })}
          />
          {reads || env.wait_for_ci ? (
            <Toggle {...own} name="Wait for its checks" hint="A push that fails them doesn't deploy." on={!!env.wait_for_ci} set={(wait_for_ci) => put({ wait_for_ci })} />
          ) : (
            <Setting name="Wait for its checks" hint="roll can't read this repository's checks. For GitHub that takes roll's GitHub app, for GitLab and Bitbucket a login under Source." control={<Is>Off</Is>} />
          )}
        </>
      )}
      {service.source.kind === "image" && !service.source.image.includes("@") && <Toggle {...own} name="Follow its tag" hint="Deploys when something new is pushed under the same tag." on={!!env.follow_tag} set={(follow_tag) => put({ follow_tag })} />}
      {!env.ephemeral && <OneOf
        name="Who says yes"
        hint={env.approvals ? "Besides whoever deploys it." : undefined}
        may={may.manage}
        value={env.approvals ?? 0}
        options={[[0, "Nobody has to"], [1, "One other person"], [2, "Two others"], [3, "Three others"]]}
        set={(n) => put({ approvals: n || null }, n ? `${n === 1 ? "One other person says" : `${n} others say`} yes first` : "It goes live without a yes")}
      />}
      <Frozen s={s} />
      <Folded title="More about deploys">
        {kind === "git" && <Text {...own} name="New tags too" hint="Each new tag that matches is deployed once." value={env.deploy_tags} none="None" save={(deploy_tags) => put({ deploy_tags })} />}
        <Toggle {...own} name="Take changed secrets by itself" hint="When a shared secret changes, it starts again with the new one." on={!!env.redeploy_on_secrets} set={(redeploy_on_secrets) => put({ redeploy_on_secrets })} />
        {code && <Toggle {...own} name="Show each deploy on its commit" on={env.report !== false} set={(report) => put({ report })} />}
        {!env.ephemeral && (
          <Count
            {...own}
            name="Keep older versions for"
            hint="To go back to one. The newest ten are always kept."
            value={env.keep_days || undefined}
            unit="days"
            none="No longer"
            most={90}
            set={async (keep_days, say) => {
              const fewer = (env.keep_days ?? 0) > (keep_days ?? 0);
              if (fewer && !(await confirmAction(keep_days ? `Keep versions for ${keep_days} days? What's older is deleted, except the newest ten, and nobody can go back to it.` : "Keep only the newest ten? What's older is deleted, and nobody can go back to it.", { action: "Keep fewer", danger: true }))) return false;
              void put({ keep_days }, say, { was: { keep_days: env.keep_days || null }, gone: fewer });
            }}
          />
        )}
      </Folded>
    </>
  );
}

/** Nothing goes live while it's on, but a person who may can still say so. */
function Frozen({ s: { env, may, put } }: Props) {
  const { freeze } = env;
  const hours = freeze?.windows ?? [];
  const now = !!env.frozen || (!!freeze && !hours.length);
  const set = (next: Freeze | null, say: string) => put({ freeze: next }, say, { shown: { freeze: next ?? undefined, frozen: next && !next.windows?.length ? { until: next.until, reason: next.reason } : undefined } });
  const by = (next: typeof hours, say: string, timezone = freeze?.timezone) => set(next.length ? { ...freeze, windows: next, timezone } : null, say);
  return (
    <Setting
      name="Stop all deploys"
      hint={now ? [env.frozen?.until ? `They're stopped until ${stamp(env.frozen.until)}.` : hours.length ? "They're stopped now." : "They're stopped until somebody lifts it.", env.frozen?.reason].filter(Boolean).join(" ") : hours.length ? "In these hours. Going back always works." : may.manage ? "For a holiday or a big day. Going back always works." : undefined}
      control={
        !may.manage ? (
          <Is>{now ? "On" : "Off"}</Is>
        ) : now && !hours.length ? (
          <button type="button" className="ls-button" onClick={() => set(null, "Deploys go live again")}>
            Lift it
          </button>
        ) : (
          !hours.length && (
            <button type="button" className="ls-button" onClick={() => set({}, "Nothing goes live until it's lifted")}>
              Stop them now
            </button>
          )
        )
      }
    >
      {(hours.length > 0 || (may.manage && !now)) && (
        <>
          {hours.length > 0 && (
            <Lines>
              {hours.map((w) => (
                <Line key={w.from + w.to} remove={may.manage ? () => by(hours.filter((x) => x !== w), "Those hours are off") : undefined} label="Remove these hours">
                  <b>{sayHours(w)}</b>
                  <span className="ls-gap" />
                  <span className="ls-less">{freeze?.timezone ?? "UTC"}</span>
                </Line>
              ))}
            </Lines>
          )}
          {may.manage && hours.length < 14 && <AddHours add={(w, timezone) => by([...hours, w], `No deploys from ${sayHours(w)}`, freeze?.timezone ?? timezone)}>Stop them every week</AddHours>}
        </>
      )}
    </Setting>
  );
}

const STEPS = [[60, "1 minute"], [120, "2 minutes"], [300, "5 minutes"], [900, "15 minutes"], [3600, "1 hour"]] as const;
const HOLES = [["none", "Goes live anyway"], ["critical", "Stops if they're critical"], ["high", "Stops from high"], ["medium", "Stops from medium"], ["low", "Always stops"]] as const;
type Way = "once" | "steps" | "after";

/** The other services of its project, by name. */
export function useServices({ project, app }: Desk) {
  const { inventory } = useWorkspace();
  return project.resources.filter((r) => r.kind === "service" && r.ref !== app.id).flatMap((r) => inventory.get("service:" + r.ref)?.name ?? []);
}

/** How a new version takes over from the one that's live. */
export function GoingLive({ s }: Props) {
  const { service, may, start, desk } = s;
  const r = service.run;
  const others = useServices(desk);
  const rollout: NonNullable<Run["rollout"]> = r.rollout ?? { steps: [], step_s: 120, error_pct: 5 };
  const alone = !!r.volume && !r.volume.shared;
  const way: Way = alone || rollout.overlap === false ? "after" : rollout.steps.length ? "steps" : "once";
  const roll = (now: Partial<typeof rollout>, say?: string) => {
    const next = Object.fromEntries(Object.entries({ ...rollout, ...now }).filter(([, v]) => v !== undefined && v !== null)) as typeof rollout;
    start({ rollout: next.steps.length || next.overlap === false || next.untested === false ? next : null }, say);
  };
  const own = { may: may.service };
  const http = r.type === "web" && !r.tcp && !r.udp;
  return (
    <>
      {alone ? (
        <Setting name="A new version" hint="One instance at a time writes to its disk, so there's a short gap." control={<Is>Starts when the old one has stopped</Is>} />
      ) : (
        <OneOf
          {...own}
          name="A new version"
          hint={way === "after" ? "There's a short gap, but two never run at once." : way === "steps" ? "It goes back by itself when they get errors." : "Once it's ready, everybody gets it."}
          value={way}
          options={[["once", "Takes over at once"], ...(http ? [["steps", "Gets a few visitors first"] as const] : []), ["after", "Starts when the old one has stopped"]]}
          set={(v) => roll({ steps: v === "steps" ? [10, 50] : [], overlap: v === "after" ? false : undefined })}
        />
      )}
      {way === "steps" && (
        <>
          <Names
            {...own}
            name="Its share of the visitors"
            hint="One after the other, then all of them."
            most={5}
            all={rollout.steps.map((n) => n + "%")}
            add="Add a step"
            example="25%"
            wrong={(v) => (/^\d{1,2}%?$/.test(v) && parseInt(v) > 0 ? undefined : "From 1 to 99")}
            set={(all) => roll({ steps: [...new Set(all.map((v) => parseInt(v)))].sort((a, b) => a - b) })}
          />
          <OneOf {...own} name="Each step lasts" value={rollout.step_s} options={STEPS} set={(step_s) => roll({ step_s })} />
          <Either {...own} name="Then" value={rollout.manual ? "yes" : "on"} options={[["on", "Goes on by itself"], ["yes", "Waits for a yes"]]} set={(v) => roll({ manual: v === "yes" || undefined })} />
          <Count {...own} name="Goes back at" hint="Errors out of every hundred requests, when the old version has fewer." value={rollout.error_pct} unit="%" none="5%" most={100} set={(n, say) => roll({ error_pct: n ?? 5 }, say)} />
          <Folded title="More reasons to go back">
            <Count {...own} name="It's slower by" hint="Than the old version, for the slowest one in twenty." value={rollout.p95_pct} unit="%" none="Off" most={1000} set={(n, say) => roll({ p95_pct: n ?? undefined }, say)} />
            {r.slo && <Count {...own} name="It uses up its objective" hint="So many times faster than it can afford." value={rollout.slo_burn} unit="times" none="14.4 times" most={1000} set={(n, say) => roll({ slo_burn: n ?? undefined }, say)} />}
            <Toggle {...own} name="Its browser checks fail" hint="They run on the new version before anybody gets it." on={!!rollout.checks} set={(on) => roll({ checks: on || undefined })} />
          </Folded>
        </>
      )}
      {way === "once" && http && service.source.kind === "repo" && (
        <Toggle {...own} name="A push nothing tested starts small" hint="It gets one request in ten for 30 seconds, and goes back if those fail." on={rollout.untested !== false} set={(on) => roll({ untested: on ? undefined : false })} />
      )}
      <Toggle {...own} name="Go back by itself" hint="When a new version keeps ending in its first ten minutes." on={!!r.rollback_on_crash} set={(on) => start({ rollback_on_crash: on || null })} />
      <OneOf {...own} name="Known security holes" hint="Every version is looked through for them." value={r.block_on ?? "none"} options={HOLES} set={(v) => start({ block_on: v === "none" ? null : v })} />
      <Folded title="More about going live">
        {http && <Toggle {...own} name="Keep open pages on their version" hint="A page somebody has open keeps talking to the version it came from, for a day." on={!!r.skew_protection} set={(on) => start({ skew_protection: on || null })} />}
        {service.source.kind !== "image" && <Toggle {...own} name="Build again when its base is updated" hint="The same code on the newer base image, for its security fixes." on={!!r.rebuild_on_base} set={(on) => start({ rebuild_on_base: on || null })} />}
        {(others.length > 0 || r.release_after) && (
          <>
            <OneOf {...own} name="After another app" hint="When one push changes both, this one waits until that one is live." value={r.release_after ?? ""} options={[["", "No"], ...others.map((n) => [n, n] as const)]} set={(v) => start({ release_after: v || null, ...(!v && r.release_wait_s && { release_wait_s: null }) })} />
            {r.release_after && <Count {...own} name="Wait for it at most" value={r.release_wait_s && Math.round(r.release_wait_s / 60)} unit="minutes" none="30 minutes" most={360} set={(n, say) => start({ release_wait_s: n && n * 60 }, say)} />}
          </>
        )}
      </Folded>
    </>
  );
}

/** Why somebody only looks here, and whom to ask. */
export function OnlyLook({ s: { may, desk, env }, shared }: Props & { /** For what every environment runs with. */ shared: boolean }) {
  if (shared ? may.service : may.deploy) return null;
  return (
    <p className="ap-only">
      {!desk.can.anywhere.change ? "You can look at these." : shared ? "Only admins change these, as Production runs with them too." : `Only admins change ${envName(env.name)}'s.`} <AskAdmins environment={shared ? undefined : { name: env.name }} />
    </p>
  );
}
