import type { ProjectFindings } from "@roll/secrets/types";
import { KeyRound } from "lucide-react";
import { Link } from "@/components/link";
import { useKnown } from "@/lib/known";
import { ISSUE_TITLE } from "@/lib/secrets-issues";
import { pathOf, read, type Sent } from "../resource/secrets/read";
import { toDoNow } from "../resource/secrets/syncs";

type Found = ProjectFindings["findings"][number];
type Props = { projects: ProjectFindings[]; /** Where one is put right. */ to: (project: string, f: Found) => string };

/** Home's list of the secrets to fix, each by name. */
export function SecretsToFix({ projects, to }: Props) {
  return (
    // All of them can be put right since Health looked: then there's nothing under its name.
    <section className="arrive mt-10 [&:not(:has(a))]:hidden">
      <h2 className="text-[17px] font-semibold tracking-[-0.03em]">Secrets to fix</h2>
      <div className="mt-3 divide-y divide-line rounded-xl border border-line-2 bg-sheet">
        {projects.map((p) => (
          <InProject key={p.project} p={p} to={to} />
        ))}
      </div>
    </section>
  );
}

function InProject({ p, to }: { p: ProjectFindings; to: Props["to"] }) {
  const some = p.findings.slice(0, 5);
  // A finding has only a sync's id: where it goes, and which secret it signs in with, is in the list of them.
  const path = p.project && some.some((f) => f.issue.startsWith("sync_")) ? `${pathOf(p.project)}/syncs` : null;
  const sent = useKnown<Sent>(path, { read: () => read(path!) });
  const waits = !!path && !sent.value && !sent.error;
  return some.map((f) => {
    const said = f.resource ? undefined : saidOf(f, sent.value);
    // Put right since Health looked.
    if (said === null) return null;
    const [title, detail] = said ? [said.title, said.detail] : [ISSUE_TITLE[f.issue] ?? f.issue, f.detail];
    return (
      <Link
        key={`${f.environment}/${f.path}/${f.key}/${f.issue}`}
        href={to(p.project, f)}
        className="flex flex-wrap items-center gap-x-3 gap-y-1 px-5 py-3 text-[13px] transition-colors hover:bg-fg/[0.03]"
      >
        <KeyRound className="size-3.5 text-muted" />
        <span className="min-w-0 wrap-anywhere text-fg">{p.project_name || "In no project"}</span>
        {!(waits && f.issue.startsWith("sync_")) && (
          <>
            <span className={`min-w-0 wrap-anywhere text-muted ${said ? "" : "font-mono"}`}>{said?.name ?? f.resource?.name ?? f.key}</span>
            <span className="text-subtle">{f.environment}</span>
            {/* What it is, as the Secrets page calls it: never the issue's id. */}
            <span className="flex min-w-0 max-w-full items-baseline gap-2 text-[12.5px] sm:ml-auto">
              <span className="shrink-0 text-danger max-sm:shrink">{title}</span>
              {detail && (
                <span title={detail} className="min-w-0 wrap-anywhere text-muted sm:truncate">
                  {detail}
                </span>
              )}
            </span>
          </>
        )}
      </Link>
    );
  });
}

/** What the Secrets page says of one that isn't about a secret. Undefined for a secret, null where nothing is wrong any more. */
function saidOf(f: Found, sent: Sent | undefined) {
  const t = toDoNow([f], { syncs: sent?.syncs.filter((s) => s.id === f.key) ?? [], kinds: sent?.kinds ?? [] }).bad[0];
  if (!t) return null;
  const said = t.sync ?? t.other ?? (t.cert && { name: t.cert.item, says: t.cert.says }) ?? (t.source ? { name: t.key, says: t.source } : undefined);
  if (!said) return undefined;
  const { name, says } = said;
  const end = says.startsWith("Stopped, ") ? "Stopped".length : says.indexOf(". ");
  return end < 0 ? { name, title: says, detail: "" } : { name, title: says.slice(0, end), detail: says.slice(end + 2) };
}
