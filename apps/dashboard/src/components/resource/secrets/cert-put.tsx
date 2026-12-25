import { useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import type { Link } from "@/lib/secrets-api";
import { usePageAddress } from "../address";
import { Choice, Pick as Choose } from "../settings";
import { Chips } from "../values";
import { fills, list, namesWrong, parts, type Sort } from "./certs";
import { Ask, CertForm, forLong, numberWrong, useFields } from "./certs-form";
import { folderPath, folderWrong, idOf, useFolder, versionOf } from "./data";
import { Input } from "./let-in";
import type { Room } from "./several";
import { listed } from "./words";
import { useWrite } from "./write";

type What = { sort: Exclude<Sort, "key">; id: string; name: string; /** Where it may be, when not everywhere. */ environments?: string[]; domains?: string[]; logins?: string[]; /** Days or minutes one lives at most. */ most?: number };
const KEY = /^[A-Za-z_][A-Za-z0-9_]*$/;

/** Fills secrets from a certificate: which part has which name, and where. */
export function PutInSecrets({ room: { of, project }, what, close }: { room: Room; what: What; close: () => void }) {
  const { kind, of: fields } = parts[what.sort];
  const { write, nameOf } = useWrite(project.id, of);
  const may = of.mine.filter((e) => !what.environments || what.environments.includes(e.slug));
  const { asked } = usePageAddress();
  const [envs, setEnvs] = useState<string[]>(() => may.map((e) => e.slug).filter((e) => e === asked.env || may.length === 1));
  const most = Math.max(1, Math.floor((what.most ?? 90) / 2));
  const { v: typed, set } = useFields<string>({ folder: "", names: "", days: String(Math.min(30, most)) });
  const [each, setEach] = useState<"managed" | "dynamic">(what.sort === "web" ? "managed" : "dynamic");
  const [minutes, setMinutes] = useState(60);
  const [logins, setLogins] = useState<string[]>(what.logins?.length === 1 ? what.logins : []);
  const path = folderPath(typed.folder);
  useFolder(of, path);
  const cellOf = (key: string, env: string) => of.secrets.find((s) => s.id === idOf(path, key))?.cells[env];
  // A name that's taken there isn't offered: saving would take the place of its value.
  const before = fields.some((f) => !f.rare && envs.some((env) => cellOf(f.as, env)?.source === "own")) ? `${what.name.toUpperCase().replace(/[^A-Z0-9]+/g, "_").replace(/^(?=\d)/, "_")}_` : "";
  const v: Record<string, string> = { ...Object.fromEntries(fields.map((f) => [f.field, f.rare ? "" : before + f.as])), ...typed };
  const used = fields.filter((f) => v[f.field].trim());
  const keyWrong = (field: string) => {
    const key = v[field].trim();
    if (!key) return undefined;
    if (!KEY.test(key)) return "Letters, digits and _, not a digit first";
    return used.some((f) => f.field !== field && v[f.field].trim() === key) ? "Two of them have this name" : undefined;
  };
  const there = (field: string) => {
    const at = envs.filter((env) => v[field].trim() && cellOf(v[field].trim(), env)?.source === "own");
    return at.length ? `It's there in ${listed(at.map(nameOf))}. This takes the place of its value` : undefined;
  };
  const dynamic = each === "dynamic";
  const wrong = {
    envs: envs.length ? undefined : "Pick an environment",
    folder: folderWrong(v.folder),
    names: what.sort === "ca" ? (list(v.names).length ? namesWrong(v.names) : "Say what it's for") : undefined,
    logins: what.sort === "ssh" && !logins.length ? "Pick a login" : undefined,
    days: what.sort === "ca" && !dynamic ? (v.days.trim() ? numberWrong(v.days, 1, most) : "Say how often") : undefined,
    keys: used.length ? fields.map((f) => keyWrong(f.field)).find(Boolean) : "Name one of them",
  };
  const lives = [15, 60, 480, 1440, 10080].filter((m) => m <= (what.sort === "ssh" ? (what.most ?? 24) * 60 : (what.most ?? 90) * 1440));

  const save = async () => {
    // One private key in both means whoever reads the open one has production's.
    const all = [...new Set([...envs, ...fills(of.secrets, what.id).flatMap((s) => s.envs)])];
    const safe = all.filter((s) => of.envs.find((e) => e.slug === s)?.protected);
    const both = what.sort === "web" && safe.length > 0 && safe.length < all.length;
    if (both && !(await confirmAction(`Put ${what.name} in ${listed(envs.map(nameOf))}? ${listed(all.map(nameOf))} would have the same private key, so whoever may see it in ${listed(all.filter((s) => !safe.includes(s)).map(nameOf))} has ${listed(safe.map(nameOf))}'s too.`, { action: "Put it there", danger: false }))) return;
    const options = {
      ...(what.sort === "ca" && { names: list(v.names) }),
      ...(what.sort === "ssh" && { principals: logins }),
      ...(what.sort !== "web" && (dynamic ? { ttl_minutes: minutes } : { rotate_days: +v.days })),
    };
    const link = (field: string): Link => ({ kind, ref: what.id, field, mode: dynamic ? "dynamic" : "managed", ...(Object.keys(options).length && { options }) });
    const keys = listed(used.map((f) => v[f.field].trim()));
    const done = await write(
      envs.map((env) => ({ env, path, ...(both && { confirm: what.id }), ops: used.map((f) => ({ op: "set" as const, key: v[f.field].trim(), link: link(f.field), if_version: versionOf(cellOf(v[f.field].trim(), env)) })) })),
      { done: `${keys} ${used.length > 1 ? "come" : "comes"} from ${what.name} in ${listed(envs.map(nameOf))} now`, failed: `Couldn't put ${what.name} in secrets`, message: `linked ${what.name}` },
    );
    if (done) close();
  };
  return (
    <CertForm back={close} say={`Put ${what.name} in secrets`} word="Put it there" doing="One moment…" wrong={Object.values(wrong).some(Boolean)} save={save}>
      {(tried) => (
        <>
          <Ask label="In" wrong={tried ? wrong.envs : undefined}>
            <Chips label="In" of={may} on={envs} set={setEnvs} />
          </Ask>
          {of.folders.length > 0 && <Input field={{ id: "folder", label: "Folder", placeholder: "The top one" }} value={v.folder} set={set("folder")} shown={wrong.folder} />}
          {what.sort === "ca" && <Input field={{ id: "names", label: "For", placeholder: `api.${what.domains?.[0] ?? "svc.internal"}`, hint: "The names it's reached by, with a comma between" }} value={v.names} set={set("names")} auto shown={tried ? wrong.names : undefined} />}
          {what.sort === "ssh" && (
            <Ask label="Logs in as" wrong={tried ? wrong.logins : undefined}>
              <Chips label="Logs in as" of={(what.logins ?? []).map((l) => ({ slug: l, name: l }))} on={logins} set={setLogins} />
            </Ask>
          )}
          {what.sort === "ca" && (
            <Ask label="A new one" hint={dynamic ? "Everything that reads it gets its own, and roll never keeps the key" : undefined}>
              <Choice label="A new one" value={each} options={[["dynamic", "For each reader"], ["managed", "Every so often"]]} onChange={setEach} />
            </Ask>
          )}
          {what.sort === "ca" && !dynamic && <Input field={{ id: "days", label: "After days", placeholder: String(Math.min(30, most)) }} value={v.days} set={set("days")} shown={tried ? wrong.days : undefined} />}
          {what.sort !== "web" && dynamic && (
            <Ask label="Each works for">
              <Choose label="Each works for" value={minutes} options={lives.map((m) => [m, forLong(m)] as const)} onChange={setMinutes} />
            </Ask>
          )}
          {fields.map((f) => (
            <Input key={f.field} field={{ id: f.field, label: `${f.name} as`, placeholder: "Leave it out", hint: there(f.field) }} value={v[f.field]} set={(x) => set(f.field)(x.toUpperCase().replace(/[\s-]+/g, "_"))} shown={(tried && !used.length && f === fields[0] && wrong.keys) || keyWrong(f.field)} />
          ))}
        </>
      )}
    </CertForm>
  );
}
