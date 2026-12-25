import { useState } from "react";
import { appsApi } from "@/lib/apps-api";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import type { PageProps } from "../page";
import { pastStop } from "../service/stopped";
import { Origin } from "../values";
import type { Project, Secret } from "./data";
import { behind, type User } from "./used";
import { listed } from "./words";

/** The apps that start with it, and which of them still run with what it was before. */
export function UsedBy({ who, s, of, can, again }: { who: readonly User[]; s: Secret; of: Project; can: PageProps["can"]; again: () => Promise<unknown> | void }) {
  const [busy, setBusy] = useState<string>();
  const late = who.flatMap((u) => { const envs = behind(u, s); return envs.length ? [{ u, envs }] : []; });
  const fine = who.filter((u) => !late.some((l) => l.u === u));
  const deploy = async (u: User, envs: User["environments"]) => {
    setBusy(u.id);
    try {
      for (const e of envs) {
        const here = can.in({ name: e.name });
        const past = await pastStop(e, { past: here.change && here.manage });
        if (past === undefined) return;
        await toDo(`Deploy ${u.name}`, () => appsApi.redeploy(u.id, e.name, { message: `${s.key} changed` }, past));
      }
      showNotice({ text: `${u.name} is being deployed` });
    } catch (e) {
      noticeFailed(`Couldn't deploy ${u.name}`, e);
    } finally {
      setBusy(undefined);
      void again();
    }
  };
  return (
    <>
      {late.map(({ u, envs }) => {
        const fresh = envs.every((e) => s.cells[e.name]?.version === 1);
        const where = u.environments.length > 1 ? ` in ${listed(envs.map((e) => of.envs.find((x) => x.slug === e.name)?.name ?? e.name))}` : "";
        const mine = envs.filter((e) => can.in({ name: e.name }).change);
        return (
          <div className="sk-late" key={u.id}>
            <Origin kind="service" size={16} />
            <span>
              {u.name}
              <small>{fresh ? "Doesn't have it yet" : "Has the old value"}{where}</small>
            </span>
            {mine.length > 0 && (
              <button className="sk-button sk-outline" disabled={!!busy} title="The same version again. No build, so it takes seconds" onClick={() => void deploy(u, mine)}>
                {busy === u.id ? "Deploying…" : "Deploy"}
              </button>
            )}
          </div>
        );
      })}
      {fine.length > 0 && (
        <div className="sk-users">
          {fine.map((u) => (
            <span key={u.id}>
              <Origin kind="service" size={16} />
              {u.name}
            </span>
          ))}
        </div>
      )}
    </>
  );
}
