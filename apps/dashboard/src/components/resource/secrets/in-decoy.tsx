import { useState } from "react";
import { useKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import type { LinkTarget, NewDecoy } from "@/lib/secrets-api";
import { usePageAddress } from "../address";
import { Pick } from "../settings";
import { idOf, pathOf, read, useApi } from "./data";
import { keyWrong } from "./links";
import { InForm, Labelled, Text, type In } from "./ways-in";

/** Names somebody who shouldn't be looking would try first. */
const baits = { rlt: ["LEGACY_DEPLOY_TOKEN", "ROLL_ADMIN_TOKEN", "BACKUP_API_TOKEN"], postgres: ["LEGACY_DATABASE_URL", "REPORTING_DB_URL", "PG_ADMIN_URL"] } as const;

/** One that nothing uses: whoever does found it where they shouldn't have looked. */
export function Decoy({ of, project, path, back, close }: In) {
  const api = useApi(project.id);
  const { asked, go } = usePageAddress();
  const at = `${pathOf(project.id)}/links`;
  const dbs = useKnown<LinkTarget[]>(at, { every: 120_000, read: () => read(at) }).value?.filter((t) => t.kind === "postgres") ?? [];
  const [like, setLike] = useState("rlt");
  const [name, setName] = useState("");
  const [env, setEnv] = useState<string>((of.mine.find((e) => e.slug === asked.env) ?? of.mine.find((e) => e.protected) ?? of.mine.at(-1))?.slug ?? "");
  const names = baits[like === "rlt" ? "rlt" : "postgres"].filter((b) => !of.secrets.some((s) => s.id === idOf(path, b)));
  const wrong = !name ? undefined : of.secrets.find((s) => s.id === idOf(path, name))?.cells[env] ? "There's one with that name" : keyWrong(name, []);
  const where = of.envs.find((e) => e.slug === env)?.name;

  const plant = async () => {
    if (!name || wrong || !env) return;
    const it = { key: name, ...(path !== "/" && { path }) };
    const d: NewDecoy = like === "rlt" ? { ...it, kind: "rlt" } : { ...it, kind: "postgres", resource: like };
    try {
      await toDo(`Put a decoy in ${where}`, () => api.addDecoy(env, d));
      showNotice({ text: `${name} is in ${where}. You'll hear when somebody tries it`, action: { label: "Open", run: () => go({ add: null, item: idOf(path, name) }) } });
      close();
    } catch (e) {
      noticeFailed("Couldn't put it in", e);
    }
    of.changed();
  };
  return (
    <InForm back={back} save={plant}>
      {(busy) => (
        <>
          <div className="sk-baited">
            <Text label="Name" value={name} set={(v) => setName(v.trim())} auto placeholder={names[0] ?? "OLD_API_KEY"} wrong={wrong} />
            <div className="sk-chips">
              {names.map((b) => (
                <button type="button" key={b} aria-pressed={name === b} onClick={() => setName(b)}>
                  <code>{b}</code>
                </button>
              ))}
            </div>
          </div>
          <Labelled label="Looks like">
            <Pick label="Looks like" value={like} options={[["rlt", "A roll token"], ...dbs.map((d) => [d.ref, `A login of ${d.name}`] as const)]} onChange={setLike} />
          </Labelled>
          <Labelled label="In">
            <Pick label="In" value={env} options={of.mine.map((e) => [e.slug, e.name] as const)} onChange={setEnv} />
          </Labelled>
          <p className="sk-note">It opens nothing. Admins see that it's a decoy, and hear at once when somebody tries it.</p>
          <div className="sk-actions">
            <button className="sk-button sk-primary" disabled={busy || !name || !!wrong || !env}>
              {busy ? "One moment…" : "Put it in"}
            </button>
          </div>
        </>
      )}
    </InForm>
  );
}
