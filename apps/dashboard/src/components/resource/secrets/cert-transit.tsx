import { useState } from "react";
import { Connecting } from "@/components/loading";
import { confirmAction } from "@/components/confirm-dialog";
import { useKnown } from "@/lib/known";
import type { TransitKey, TransitKeyType, TransitPublicKey } from "@/lib/secrets-api";
import { send } from "@/lib/secrets-call";
import { Choice, Pick as Choose } from "../settings";
import { Fact, Fold, Unread } from "../values";
import { nameWrong, periods, sayPeriod, typeName, types } from "./certs";
import { Ask, CertForm, Made, marks, useDo, useFields, type Of } from "./certs-form";
import { Code } from "./connect";
import { pathOf, read } from "./data";
import { Input } from "./let-in";
import { many, when } from "./words";

export function TransitForm({ project, back, done }: { project: string; back: () => void; done: (id: string) => void }) {
  const { v, set } = useFields({ name: "" });
  const [type, setType] = useState<TransitKeyType>("aes256-gcm96");
  const [every, setEvery] = useState(0);
  const wrong = v.name.trim() ? nameWrong(v.name) : "It needs a name, your app asks for it by that";
  return (
    <CertForm
      head={{ mark: marks.key, title: "An encryption key", does: "Your app sends roll what to encrypt or sign. The key itself never leaves roll" }}
      back={back}
      say={`Add ${v.name.trim() || "it"}`}
      word="Make it"
      doing="Making it…"
      wrong={wrong}
      save={async () => done((await send<TransitKey>("POST", `${pathOf(project)}/transit`, { name: v.name.trim(), type, ...(every && { auto_rotate_period: every }) })).id)}
    >
      {(tried) => (
        <>
          <Input field={{ id: "name", label: "Name", placeholder: "cards" }} value={v.name} set={set("name")} auto shown={tried ? wrong : undefined} />
          <Ask label="Kind">
            <Choose label="Kind" value={type} options={types} onChange={setType} />
          </Ask>
          <Ask label="A new version" hint={every ? "What's encrypted with the old ones still opens" : undefined}>
            <Choose label="A new version" value={every} options={periods} onChange={setEvery} />
          </Ask>
        </>
      )}
    </CertForm>
  );
}

const uses = {
  Terminal: (k: TransitKey, signs: boolean) => `echo -n 'hello' | roll secrets transit ${signs ? "sign" : "encrypt"} ${k.name}`,
  Node: (k: TransitKey, signs: boolean) => `const key = secrets.transit("${k.name}");\n${signs ? `const signature = await key.sign("hello");` : `const sealed = await key.encrypt("hello");\nconst opened = await key.decrypt(sealed);`}`,
};
export function TransitOpened({ room, x, again }: Of<TransitKey>) {
  const { can, project } = room;
  const { busy, run } = useDo(again);
  const at = `${pathOf(project.id)}/transit/${encodeURIComponent(x.name)}`;
  const [how, setHow] = useState<keyof typeof uses>("Terminal");
  const signs = x.type === "ecdsa-p256";
  const set = (say: string, body: object, done: string) => run(say, () => send("PATCH", at, body), done);
  const oldest = async (min: number) => {
    const gone = min - x.min_decrypt_version;
    if (min > x.min_decrypt_version && !(await confirmAction(`Stop opening what's older than version ${min}? What was encrypted with ${gone === 1 ? `version ${x.min_decrypt_version}` : `versions ${x.min_decrypt_version} to ${min - 1}`} doesn't open until you allow it again.`, { action: "Stop opening it", danger: false }))) return;
    await set(`Change what ${x.name} still opens`, { min_decrypt_version: min }, min > 1 ? `${x.name} opens version ${min} and newer now` : `${x.name} opens every version again`);
  };
  const rotate = async () => {
    if (!(await confirmAction(`Make a new version of ${x.name}? What's encrypted from now on uses it. What's there already still opens.`, { action: "Make it", danger: false }))) return;
    await run(`Make a new version of ${x.name}`, () => send("POST", `${at}/rotate`), `${x.name} is at version ${x.latest_version + 1}`);
  };
  const remove = async () => {
    if (!(await confirmAction(`Delete ${x.name}? Whatever was encrypted with it can never be opened again. There's no way back.`, { action: "Delete for good", danger: true, word: x.name }))) return;
    await run(`Delete ${x.name}`, () => send("DELETE", `${at}?confirm=${encodeURIComponent(x.name)}`), `${x.name} is deleted`);
  };
  const last = x.versions.at(-1);
  return (
    <>
      <div className="sk-facts">
        <Fact name="Kind">
          <b>{typeName(x.type)}</b>
        </Fact>
        <Fact name="Version">
          <b>
            {x.latest_version}
            {last && `, ${last.imported ? "brought in" : "made"} ${when(last.created_at)}`}
          </b>
        </Fact>
        <Fact name="A new version">
          {can.manage ? <Choose label="A new version" value={x.auto_rotate_period} options={periods.some(([s]) => s === x.auto_rotate_period) ? periods : [...periods, [x.auto_rotate_period, sayPeriod(x.auto_rotate_period)] as const]} onChange={(s) => void set(`Change when ${x.name} gets a new version`, { auto_rotate_period: s }, s ? `${x.name} gets a new version ${sayPeriod(s).toLowerCase()}` : `${x.name} gets a new version only by hand`)} /> : <b>{sayPeriod(x.auto_rotate_period)}</b>}
        </Fact>
        {x.next_rotation && (
          <Fact name="The next one">
            <b>{x.next_rotation <= Date.now() ? "Now" : when(x.next_rotation)}</b>
          </Fact>
        )}
        {x.latest_version > 1 && (
          <Fact name={signs ? "Still checks" : "Still opens"}>
            {can.manage ? <Choose label="The oldest version it still opens" value={x.min_decrypt_version} options={x.versions.map((_, i) => [i + 1, i ? (i + 1 === x.latest_version ? `Only version ${i + 1}` : `Version ${i + 1} and newer`) : "Every version"] as const)} onChange={(m) => void oldest(m)} /> : <b>{x.min_decrypt_version > 1 ? `Version ${x.min_decrypt_version} and newer` : "Every version"}</b>}
          </Fact>
        )}
        <Made x={x} />
      </div>
      {can.manage && (
        <div className="sk-actions sk-over">
          <button className="sk-button sk-outline" disabled={busy} onClick={() => void rotate()}>
            New version now
          </button>
          <button className="sk-button" data-danger disabled={busy} onClick={() => void remove()}>
            Delete
          </button>
        </div>
      )}
      <div className="sk-folds">
        <Fold title="Use it">
          <Choice label="Use it from" value={how} options={(Object.keys(uses) as (keyof typeof uses)[]).map((k) => [k, k] as const)} onChange={setHow} />
          <Code>{uses[how](x, signs)}</Code>
        </Fold>
        <Fold title="Check its signatures elsewhere" says="Its public key">
          <Public at={at} />
        </Fold>
      </div>
    </>
  );
}
function Public({ at }: { at: string }) {
  const heard = useKnown<TransitPublicKey[]>(`${at}/public`, { read: () => read(`${at}/public`) });
  const [older, setOlder] = useState(false);
  if (!heard.value) return heard.error ? <Unread what="its public key" error={heard.error} again={heard.again} /> : <Connecting shape="lines" label="Reading its public key" />;
  const all = [...heard.value].sort((a, b) => b.version - a.version);
  return (
    <>
      {(older ? all : all.slice(0, 1)).map((k) => (
        <section className="sk-trusts" key={k.version}>
          {all.length > 1 && <h3>Version {k.version}</h3>}
          <Code>{k.pem.trim()}</Code>
        </section>
      ))}
      {!older && all.length > 1 && (
        <button className="sk-button" onClick={() => setOlder(true)}>
          {many(all.length - 1, "older version")}
        </button>
      )}
    </>
  );
}
