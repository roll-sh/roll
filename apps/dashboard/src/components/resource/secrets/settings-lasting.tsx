import { useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { useKnown } from "@/lib/known";
import { isProduction, previewsApi } from "@/lib/previews-api";
import { toDo } from "@/lib/reauth";
import { SecretsError, type Environment, type LastingAccess } from "@/lib/secrets-api";
import { lastingNotes } from "@/lib/secrets-lasting";
import { AddButton, Line, Lines, Setting } from "../settings";
import { Reading, type Desk } from "./settings-desk";
import { useWho } from "./who";
import { givesAway, listed, upper } from "./words";

const FOLD = 5;
/** What reads a protected environment later, in the name of whoever set it up: a sync, a gateway, another project. */
export function ByThemselves({ desk, e }: { desk: Desk; e: Environment }) {
  const { api, base } = desk;
  // Somebody who isn't an admin of it hears only what reads in their name.
  const found = useKnown<{ rows: LastingAccess[]; mine: boolean }>(`${base}/environments/${encodeURIComponent(e.slug)}/lasting-access`, {
    read: async () => {
      const missing = (x: unknown) => x instanceof SecretsError && x.status === 404;
      try {
        return { rows: await api.lastingAccess(e.slug), mine: false };
      } catch (x) {
        if (!missing(x)) throw x;
        return { rows: await api.lastingAccess(e.slug, true).catch((x) => (missing(x) ? [] : Promise.reject(x))), mine: true };
      }
    },
  });
  const [all, setAll] = useState(false);
  const rows = found.value?.rows ?? [];
  if (found.value && !rows.length) return null;
  return (
    <Setting name="What reads it by itself" hint="In the name of whoever set it up.">
      <Lines>
        <Reading of={found} what="what reads it" />
        {(all ? rows : rows.slice(0, FOLD)).map((r) => (
          <Row key={r.lasting.registration + r.id} desk={desk} e={e} r={r} mine={found.value!.mine} again={found.again} />
        ))}
      </Lines>
      {rows.length > FOLD && !all && <AddButton onClick={() => setAll(true)}>Show {rows.length - FOLD} more</AddButton>}
    </Setting>
  );
}

function Row({ desk, e, r, mine, again }: { desk: Desk; e: Environment; r: LastingAccess; mine: boolean; again: () => Promise<void> }) {
  const { kept, api } = desk;
  const who = useWho();
  const notes = lastingNotes(r);
  const stop = mine ? undefined : stopping(desk, e, r);
  const by = r.person || r.maker;
  const run = (what: () => Promise<unknown>, say: string) => void kept.save(() => what().finally(again), { say });
  // Its own person renews it; an admin renews anybody's.
  const renews = r.expires_at != null && r.active && (!mine || who(r.person) === "you");
  return (
    <li className="ls-line sk-lasting">
      <div>
        <b title={upper(r.what)}>{titled(desk, r.lasting)}</b>
        <span>
          {[by ? `Set up by ${who(by)}` : "Set up before this was written down", r.active ? notes.used && upper(notes.used) : "Stopped", notes.ends && upper(notes.ends), e.reveal_approval && !r.approval && "Nobody approved it"].filter(Boolean).join(" · ")}
          {r.lasting.registration === "value-reference" && ". To stop it, change that value"}
        </span>
        {r.problem && <span data-bad>{r.problem}</span>}
      </div>
      {renews && (
        <button className="ls-button" data-quiet onClick={() => run(() => toDo(`Let ${titled(desk, r.lasting)} read ${e.name} again`, () => api.renewLasting(e.slug, r.lasting.registration, r.id)), "Renewed")}>
          Renew
        </button>
      )}
      {stop && (
        <button className="ls-button" onClick={() => void confirmAction(stop.ask, { action: stop.verb, danger: /^(Delete|Remove)$/.test(stop.verb) }).then((yes) => yes && run(stop.run, stop.done))}>
          {stop.verb}
        </button>
      )}
    </li>
  );
}

/** `staging:/payments` in words. */
const place = ({ of }: Desk, at: string) => {
  const cut = at.indexOf(":");
  const env = of.envs.find((e) => e.slug === at.slice(0, cut))?.name ?? at.slice(0, cut);
  const path = at.slice(cut + 2);
  return path ? `${path} in ${env}` : env;
};
/** What it is and where the values go. The server's own sentence is its title. */
function titled(desk: Desk, { registration, name, to, keys }: LastingAccess["lasting"]) {
  const what = keys?.length ? listed(keys) : "Everything";
  switch (registration) {
    case "sync":
      return `Sync to ${to}`;
    case "identity":
      return `${name} signs in from outside`;
    case "bootstrap":
      return `One more machine for ${name}`;
    case "backup":
      return `Backups to ${to}`;
    case "promote":
      return `${what} was copied to ${place(desk, to)}`;
    case "hosts":
      return `${name} goes to ${to}`;
    case "export":
      return `Shared with ${desk.projectName(to)}`;
    case "gateway":
      return `Gateway ${name}`;
    case "preview":
      return "Previews of your code";
    case "value-reference":
      return `${name}, in ${place(desk, to)}`;
    case "import":
      return `Taken into ${place(desk, to)}`;
    case "base":
      return `Preview ${name}`;
    default:
      return upper(to);
  }
}

type Stop = { verb: string; ask: string; done: string; run: () => Promise<unknown> };
/** Each is stopped where it was made: a sync is paused, a gateway is removed. */
function stopping(desk: Desk, e: Environment, r: LastingAccess): Stop | undefined {
  const { api, project, of } = desk;
  const { name, to } = r.lasting;
  const path = r.lasting.paths[0] ?? "/";
  const [readerEnv, readerPath] = [to.slice(0, to.indexOf(":")), to.slice(to.indexOf(":") + 1) || "/"];
  const folder = path === "/" ? e.name : `${path.slice(1)} in ${e.name}`;
  const back = e.reveal_approval ? " Starting it again needs an approval." : "";
  switch (r.lasting.registration) {
    case "sync":
      return r.active ? { verb: "Pause", ask: `Pause the sync to ${name}? What's there stays, and stops being updated.${back}`, done: "Paused", run: () => api.setSyncPaused(r.id, true) } : undefined;
    case "identity":
      return r.active ? { verb: "Turn off", ask: `Turn off ${name}? What it signed in with stops working now.${back}`, done: `${name} is off`, run: () => api.setIdentityDisabled(r.id, true) } : undefined;
    case "hosts":
      return { verb: "Stop", ask: givesAway(name), done: "Stopped", run: () => api.clearHosts(e.slug, name, path) };
    case "export":
      return {
        verb: "Stop",
        ask: `Stop giving ${folder} to ${desk.projectName(to)}? What it runs with these secrets stops working once it reads them again.`,
        done: "Stopped",
        run: async () => api.setExports(e.slug, path, (await api.exports(e.slug, path)).map((x) => x.project).filter((p) => p !== to)),
      };
    case "gateway":
      return { verb: "Remove", ask: `Remove the gateway ${name}? What goes through it stops working now.`, done: `Removed ${name}`, run: () => api.deleteGateway(r.id) };
    case "backup":
      return r.active ? { verb: "Stop", ask: "Stop the backups? The ones that were made stay in the bucket.", done: "Backups are off", run: () => api.deleteBackupSchedule() } : undefined;
    case "preview":
      return {
        verb: "Stop",
        ask: `Keep previews out of ${e.name}? They read Development instead.${back}`,
        done: `Previews don't read ${e.name} any more`,
        run: async () => {
          const { secrets } = await previewsApi.settings(project.id);
          await previewsApi.putSettings(project.id, { secrets: { allow_production: false, base: isProduction(secrets.base) ? "development" : secrets.base } });
        },
      };
    case "base":
      return { verb: "Delete", ask: `Delete the preview ${name}? What was set only there is gone for good.`, done: `Deleted ${name}`, run: () => api.deleteEnvironment(name, name).finally(of.changed) };
    case "import":
      return {
        verb: "Stop",
        ask: `Stop taking ${folder} into ${place(desk, to)}? Whoever reads those from there doesn't get them any more.${back}`,
        done: "Stopped",
        run: async () => api.setImports(readerEnv, readerPath, (await api.imports(readerEnv, readerPath)).filter((i) => i.project || i.environment !== e.slug || i.path !== path)),
      };
    default:
      return undefined;
  }
}
