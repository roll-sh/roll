import { useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { appsApi, type TemplateRotation } from "@/lib/apps-api";
import { useOpenCard } from "../open";
import { Line, Lines, Setting } from "../settings";
import { listed } from "./model";
import type { Settings } from "./settings-save";
import { envName, sentence } from "./words";

/** The password the project's apps get from their link to this database. A new one is set in the running server, and the old one works until nobody has it any more. */
export function Password({ s: { service, env, may, act } }: { s: Settings }) {
  const { usedBy } = useOpenCard();
  const [did, set] = useState<TemplateRotation>();
  const [busy, setBusy] = useState(false);
  const where = envName(env.name);
  const users = usedBy.map((u) => u.name);
  const renew = async () => {
    if (!(await confirmAction(`Make a new password in ${where}? ${users.length ? `${listed(users)} ${users.length === 1 ? "is" : "are"} deployed again with it, and the old one works until then.` : "No app here uses it, so nothing is deployed."} Whoever wrote the old one down elsewhere can't get in with it any more.`, { action: "Make a new one" }))) return;
    setBusy(true);
    let made: TemplateRotation | undefined;
    await act(async () => void (made = await appsApi.rotateTemplate(service.id, env.name)), () => (made?.deployments.length ? `${listed([...new Set(made.deployments.map((d) => usedBy.find((u) => u.id === d.service)?.name ?? d.service))])} ${made.live ? "has" : "gets"} the new password` : "It has a new password"), `Make a new password for ${service.name}`);
    setBusy(false);
    set(made);
  };
  // One that never ran there has no old password either.
  const left = did?.waiting.filter((w) => !w.includes(": nothing deployed in ")) ?? [];
  return (
    <>
      <Setting
        name="A new password"
        hint={!env.active ? "Once it's deployed: there's no server yet to change it in." : may.manage ? "If the old one got out, or from time to time. No app loses its connection." : "Admins make a new one, if the old one got out."}
        control={
          may.manage && (
            <button type="button" className="ls-button" disabled={busy || !env.active} onClick={() => void renew()}>
              {busy ? "One moment…" : "Make a new one"}
            </button>
          )
        }
      />
      {left.length > 0 && (
        <Setting name="These still have the old one" hint="It works until each is deployed again.">
          <Lines>
            {left.map((w) => (
              <Line key={w}>
                <b>{w.slice(0, w.indexOf(": "))}</b>
                <span data-wide>{sentence(w.slice(w.indexOf(": ") + 2))}</span>
              </Line>
            ))}
          </Lines>
        </Setting>
      )}
    </>
  );
}
