import { useCallback, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { appsApi, type Link } from "@/lib/apps-api";
import { svc } from "@/lib/apps-services";
import { accessKnown, lendTakes, type FileAccess } from "@/lib/linkable";
import { noticeFailed, showNotice } from "@/lib/notice";
import { useProjectCan } from "@/lib/project-can";
import { toDo } from "@/lib/reauth";
import { callQuiet } from "@/lib/roll-api";
import { canDo } from "@/lib/workspace-api";
import { KIND_LABEL } from "@/lib/workspace-resources";
import { useNamed } from "../values";
import type { Env } from "./data";
import { listed } from "./model";
import type { Vars } from "./vars";
import { doing } from "./words";

export const some = (names: readonly string[]) => (names.length > 2 ? `${names[0]} and ${names.length - 1} more` : listed([...names]));

/** A link's database or bucket by the name it has in this project, or had when it left. */
export function useLinkNamed() {
  const known = useNamed();
  return useCallback((l: Link) => l.name ?? (l.deleted && l.kind !== "bucket" ? KIND_LABEL[l.kind] : known(l)), [known]);
}

/** Its variables don't reach the app any more, and no deploy goes live with it. */
export const isLost = (l?: Link) => !!l?.deleted;
/** What it starts without from now on, for the question before a restart: what runs keeps a lost link's variables until it stops. Nothing where that can't be read. */
export async function startsWithout(id: string, env?: Pick<Env, "data">) {
  const links = await callQuiet<Link[]>(`${svc(id)}/links`).catch(() => []);
  // An environment's own copy goes on, except one of Postgres: that's a branch inside the database that went.
  const vars = links.filter((l) => isLost(l) && (l.kind === "postgres" || !env?.data?.branches.some((b) => b.kind === l.kind && b.ref === l.ref))).flatMap((l) => l.vars);
  return vars.length ? ` It starts without ${some(vars)}: what gave ${vars.length > 1 ? "them" : "it"} isn't there any more.` : "";
}
export const whyLost = (service: string) =>
  `What it points to isn't in this project, so ${service} can't deploy with it`;

/** Who may link what: it hands the app what signs in to it. `known`: a bucket can be linked to be read only. */
export function useLends({ project, can, app }: Vars["desk"]) {
  const { said } = useProjectCan(project);
  const known = accessKnown(app.service.value && [app.service.value]);
  return { said, known, lends: (kind: string, ref: string, way?: FileAccess) => (said ? canDo(said, `${kind}:${ref}`, undefined, lendTakes(kind, known && way !== "write")) === "yes" : can.manage) };
}

/** What can be done to a link, the same wherever it's shown. */
export function useLinks(of: Vars) {
  const { service, id } = of;
  const named = useLinkNamed();
  const [busy, setBusy] = useState(false);
  const run = async (what: () => Promise<string>, failed: string) => {
    setBusy(true);
    try {
      showNotice({ text: await toDo(doing(failed), what) });
    } catch (e) {
      noticeFailed(failed, e);
    }
    await of.changed();
    setBusy(false);
  };
  const unlink = async (l: Link) => {
    const what = l.kind === "service" ? "" : " The login it made for this service ends too.";
    if (!(await confirmAction(`Unlink ${named(l)}? ${service} runs without ${l.vars.length ? some(l.vars) : "what it gives"} from its next deploy.${what}`, { action: "Unlink", danger: true }))) return;
    await run(async () => (await appsApi.unlink(id, l.kind, l.ref), `${named(l)} isn't linked any more`), `Couldn't unlink ${named(l)}`);
  };
  const rotate = async (l: Link) => {
    if (!(await confirmAction(`Make a new login for ${named(l)}? ${service} deploys again with it wherever it runs, and the old one ends once nothing uses it.`, { action: "Make a new one" }))) return;
    const at = (slug: string) => of.columns.find((c) => c.slug === slug)?.name ?? slug;
    await run(async () => {
      const { deployments, waiting } = await appsApi.rotateLink(id, l.kind, l.ref);
      return `${named(l)} has a new login.${deployments.length ? ` ${service} deploys with it now in ${listed(deployments.map((d) => at(d.environment)))}.` : ""}${waiting.length ? ` ${listed(waiting.map(at))} keeps the old one until its next deploy.` : ""}`;
    }, "Couldn't make a new login");
  };
  return { busy, named, unlink, rotate };
}

/** The way out for one that's lost. */
export function Mend({ l, acts: { busy, unlink } }: { l: Link; acts: ReturnType<typeof useLinks> }) {
  return (
    <button type="button" className="sk-button sk-outline" disabled={busy} onClick={() => void unlink(l)}>
      Unlink
    </button>
  );
}
