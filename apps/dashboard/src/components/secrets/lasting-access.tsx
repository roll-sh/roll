import { ArrowRightLeft, ChevronRight, Eye, Fingerprint, FolderInput, Globe, HardDrive, KeyRound, Layers, Link2, Network, Send, Share2, type LucideIcon } from "lucide-react";
import { useState } from "react";
import { isProduction, previewsApi } from "@/lib/previews-api";
import { SecretsError, type Environment, type LastingAccess } from "@/lib/secrets-api";
import { lastingNotes } from "@/lib/secrets-lasting";
import { actorLabel } from "@/lib/secrets-people";
import { confirmAction } from "@/components/confirm-dialog";
import { usePeople } from "./people";
import { useSecrets } from "./secrets-page";
import { ago, ErrorNote, errorText, ghost, stamp as stampOf, useLoad } from "./ui";

const ICONS: Record<LastingAccess["lasting"]["registration"], LucideIcon> = { sync: Send, identity: Fingerprint, hosts: Globe, export: Share2, gateway: Network, reference: Globe, bootstrap: KeyRound, backup: HardDrive, promote: ArrowRightLeft, preview: Eye, "value-reference": Link2, import: FolderInput, base: Layers };

/**
 * "Reads as people" (docs/secrets.md, "Reviewing lasting access"): what reads a protected
 * environment later as the person who made it, with the lasting approval each was made under or
 * none (made before approved reveals were turned on), its last use (flagged unused past the
 * environment's `unused_after_days`), and its end where lasting approvals end ("Lasting access
 * that ends"). Its standing admins see all of it, under the environment's switches, act on a row
 * through its registration's own route, and renew any row; anyone else sees what reads as them
 * ("mine"), to renew it before it ends.
 */
export function LastingAccessList({ env }: { env: Environment }) {
  const { api } = useSecrets();
  // 404 for the whole list: not a standing admin here, so only what reads as them (404 again:
  // they don't read the environment, nothing to show).
  const missing = (e: unknown) => (e instanceof SecretsError && e.status === 404 ? null : Promise.reject(e));
  const list = useLoad(
    () =>
      api.lastingAccess(env.slug).then(
        (rows) => ({ rows, mine: false }),
        (e) => (e instanceof SecretsError && e.status === 404 ? api.lastingAccess(env.slug, true).then((rows) => ({ rows, mine: true }), missing) : Promise.reject(e)),
      ),
    [api, env.slug],
  );
  const [open, setOpen] = useState(false);
  const rows = list.data?.rows;
  const mine = list.data?.mine ?? false;
  if (!rows?.length) return list.error ? <ErrorNote error={list.error} className="mt-2 ml-12" /> : null;
  const before = rows.filter((r) => !r.approval).length;
  return (
    <div className="mt-2 pl-12">
      <button type="button" className={ghost} aria-expanded={open} onClick={() => setOpen((o) => !o)}>
        <ChevronRight className={`size-3.5 transition-transform duration-150 ${open ? "rotate-90" : ""}`} strokeWidth={1.5} />
        {mine ? "Reads as you" : "Reads as people"}
        <span className="font-mono text-subtle">{rows.length}</span>
        {before > 0 && !mine && <span className="text-subtle">· {before} without an approval</span>}
      </button>
      {open && (
        <ul className="rise mt-1 divide-y divide-line rounded-lg border border-line">
          {rows.map((r) => (
            <Row key={`${r.lasting.registration}:${r.id}`} env={env} row={r} mine={mine} onDone={list.reload} />
          ))}
        </ul>
      )}
    </div>
  );
}

function Row({ env, row: r, mine, onDone }: { env: Environment; row: LastingAccess; mine: boolean; onDone: () => void }) {
  const { api, project } = useSecrets();
  const { dir, me } = usePeople();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const notes = lastingNotes(r);
  // Its own person renews it (a refusal for want of a lasting approval offers to ask for one); a
  // standing admin (the whole list) renews anyone's, from their session, with no approval.
  const renewable = r.expires_at != null && r.active && (!mine || r.person === me);
  // A reference or an import no person wrote (the operator, a token with no person) has no
  // person; one recorded as made before approved reveals were turned on may have no maker either.
  const who = r.person || r.maker ? actorLabel(r.person || r.maker, dir, me) : { text: "made before", title: "Made before approved reveals were turned on here: who made it wasn't recorded" };
  // A link's reader: `<environment>:<folder>` in another environment of the project.
  const [readerEnv, readerPath] = [r.lasting.to.slice(0, r.lasting.to.indexOf(":")), r.lasting.to.slice(r.lasting.to.indexOf(":") + 1) || "/"];
  const Icon = ICONS[r.lasting.registration];
  const path = r.lasting.paths[0] ?? "/";
  const action = ((): { label: string; ask: string; run: () => Promise<unknown> } | null => {
    // Stopping a row is its approvers' (the whole list); "mine" only renews.
    if (mine) return null;
    switch (r.lasting.registration) {
      case "sync":
        return r.active ? { label: "Pause", ask: `Pause this ${r.lasting.name} sync? Resuming it asks for a lasting approval here.`, run: () => api.setSyncPaused(r.id, true) } : null;
      case "identity":
        return r.active ? { label: "Disable", ask: `Disable workload identity ${r.lasting.name}? Its live tokens are revoked.`, run: () => api.setIdentityDisabled(r.id, true) } : null;
      case "hosts":
        return { label: "Unbind", ask: `Unbind ${r.lasting.name} from its hosts? Its placeholders stop working at their next use.`, run: () => api.clearHosts(env.slug, r.lasting.name, path) };
      case "export":
        return {
          label: "Unshare",
          ask: `Stop sharing ${env.slug}:${path} with ${r.lasting.to}?`,
          run: async () => {
            const now = await api.exports(env.slug, path);
            await api.setExports(
              env.slug,
              path,
              now.map((x) => x.project).filter((p) => p !== r.lasting.to),
            );
          },
        };
      case "gateway":
        return { label: "Remove", ask: `Remove gateway ${r.lasting.name}? Its link closes and its token is revoked.`, run: () => api.deleteGateway(r.id) };
      case "backup":
        return r.active ? { label: "Stop", ask: "Stop the project's scheduled backups? The backups already made stay in the bucket.", run: () => api.deleteBackupSchedule() } : null;
      // roll previews' rule: its trusted previews read here only while it allows production.
      case "preview":
        return {
          label: "Turn off",
          ask: "Turn off secrets.allow_production in this project's preview rules? Its previews then resolve as untrusted (a base named for production goes back to development), and turning it on again asks for a lasting approval here.",
          run: async () => {
            const { secrets } = await previewsApi.settings(project.id);
            await previewsApi.putSettings(project.id, { secrets: { allow_production: false, base: isProduction(secrets.base) ? "development" : secrets.base } });
          },
        };
      // A trusted ephemeral environment on this one: it goes, with what's in it.
      case "base":
        return { label: "Delete environment", ask: `Delete ephemeral environment ${r.lasting.name}? It goes at once, with everything in it.`, run: () => api.deleteEnvironment(r.lasting.name, r.lasting.name) };
      // A folder of another environment that imports this one: its import goes.
      case "import":
        return {
          label: "Remove import",
          ask: `Stop ${r.lasting.to} importing ${env.slug}:${path}? Its readers stop getting these values; importing it again asks for a lasting approval here.`,
          run: async () => {
            const now = await api.imports(readerEnv, readerPath);
            await api.setImports(
              readerEnv,
              readerPath,
              now.filter((i) => i.project || i.environment !== env.slug || i.path !== path),
            );
          },
        };
      default:
        return null;
    }
  })();
  const renew = () => {
    setBusy(true);
    api.renewLasting(env.slug, r.lasting.registration, r.id).then(
      () => (setError(null), setBusy(false), onDone()),
      (e) => (setError(errorText(e)), setBusy(false)),
    );
  };
  const act = async () => {
    if (!action || !(await confirmAction(action.ask, { action: action.label }))) return;
    setBusy(true);
    action.run().then(
      () => (setError(null), setBusy(false), onDone()),
      (e) => (setError(errorText(e)), setBusy(false)),
    );
  };
  return (
    <li className="px-3 py-2">
      <div className="flex items-start gap-2.5">
        <Icon className="mt-0.5 size-3.5 shrink-0 text-muted" strokeWidth={1.5} aria-hidden />
        <div className="min-w-0 flex-1 leading-snug">
          <div className={`text-[12.5px] ${r.active ? "" : "text-muted"}`}>
            {r.what}
            {!r.active && <span className="text-subtle">{r.lasting.registration === "promote" ? " (made once)" : " (stopped)"}</span>}
          </div>
          <div className="text-[11.5px] text-subtle">
            <span title={!r.maker || r.maker === r.person ? who.title : `${who.title} · made with ${r.maker}`}>{who.text}</span> · {ago(r.made_at)} ·{" "}
            {r.approval ? (
              <span title="The lasting approval it was made under">
                approved, <span className="font-mono">{r.approval}</span>
              </span>
            ) : (
              <span title="Made before approved reveals were turned on here, or while they were off: no one approved it">no approval</span>
            )}
            {notes.used && (
              <span title={r.last_used_at ? stampOf(r.last_used_at) : "No use recorded"}>
                {" · "}
                {notes.used}
              </span>
            )}
            {notes.ends && (
              <span title={r.expires_at ? `Its lasting approval here ends ${stampOf(r.expires_at)}` : undefined}>
                {" · "}
                {notes.ends}
              </span>
            )}
            {notes.unused && <span className="ml-1.5 rounded-full border border-line-2 px-1.5 text-[10.5px] text-muted">unused</span>}
          </div>
          {r.lasting.registration === "value-reference" && (
            <div className="text-[11.5px] text-subtle">
              To stop it, change <span className="font-mono">{r.lasting.name}</span> in <span className="font-mono">{r.lasting.to}</span>.
            </div>
          )}
          {r.problem && <div className="text-[11.5px] text-danger">{r.problem}</div>}
        </div>
        {renewable && (
          <button
            type="button"
            className={ghost}
            disabled={busy}
            onClick={renew}
            title={r.person === me ? "Renew its lasting approval: it spends a new lasting approval for exactly this" : "Renew its lasting approval for its maker: an admin's renewal spends none, and keeps the approval it was made under"}
          >
            Renew
          </button>
        )}
        {action && (
          <button type="button" className={ghost} disabled={busy} onClick={act}>
            {action.label}
          </button>
        )}
      </div>
      <ErrorNote error={error} className="mt-1.5" />
    </li>
  );
}
