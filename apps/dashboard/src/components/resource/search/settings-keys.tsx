import { useState } from "react";
import { KeyRound } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { searchApi, type KeyAccess, type NewSearchKey, type SearchLogin } from "@/lib/search-api";
import { CopyButton } from "../copy";
import { Line, Lines, Pick, Setting } from "../settings";
import { useSearch } from "./data";
import { AddForm, day, EXPIRES, Input, namesIn, Row, ShownOnce, useWait } from "./settings-parts";
import { FOR, givenBackThere, MAY, mayOf, signsIn } from "./signs-in";
import { accessOf, snippet } from "./snippets";
import { useShownOnce } from "../here";

const forOpenSearch = (a: KeyAccess) => a !== "append" && a !== "otel";
/** What apps sign in with. Each has its own, so one can be taken back and the others go on. */
export function Keys() {
  const { cluster: c, can } = useSearch();
  const [keys, set] = useState<SearchLogin[]>();
  const [made, keep] = useShownOnce<NewSearchKey>("the new key");
  const { busy, run, no } = useWait();
  const user = c.flavor === "opensearch";
  const one = user ? "user" : "key";
  if (!can.manage) return <Setting hint={`Admins make its ${one}s, and take them back.`} />;
  const show = () => run("read", async () => set((await signsIn(c)).keys));
  const revoke = async (k: SearchLogin) => {
    if (await confirmAction(`Revoke ${k.name || k.id}? Whatever signs in with it is refused from the next request on${k.made_for ? ", and roll made it, so an app or a secret depends on it" : ""}. It can't be brought back.`, { action: "Revoke", danger: true }))
      await run(k.id, async () => {
        await searchApi.revokeKey(c.id, k.id);
        set((was) => was?.filter((o) => o.id !== k.id));
      });
  };
  return (
    <Setting name={user ? "A user for each app" : "A key for each app"} hint={`So one can be taken back and the others go on.${user ? " OpenSearch's clients sign in with a name and a password." : ""}`}
      control={
        !keys && (
          <button type="button" className="ls-button" disabled={!!busy} onClick={() => void show()}>
            {busy ? "Reading them" : c.status.state === "asleep" ? `Wake it and show its ${one}s` : `Show its ${one}s`}
          </button>
        )
      }
    >
      {keys && (
        <Lines>
          {keys.map((k) => {
            // An app's user on OpenSearch has only its id: what it's for says more.
            const nameless = k.made_for && k.name === k.id;
            return (
              <Line key={k.id} label={`Revoke ${k.name || k.id}`} remove={busy || givenBackThere(k) ? undefined : () => void revoke(k)}>
                <KeyRound />
                <b data-wide title={k.id}>
                  {nameless ? FOR[k.made_for!] : k.name || k.id}
                </b>
                <span className="ls-less">{nameless ? k.id : k.made_for && FOR[k.made_for]}</span>
                <span className="ls-gap" />
                <span>{busy === k.id ? "Revoking" : mayOf(k)}</span>
                <span className="se-until">{k.expires_at ? `Until ${day(k.expires_at)}` : k.created_at ? `Since ${day(k.created_at)}` : ""}</span>
              </Line>
            );
          })}
          {!keys.length && (
            <Line>
              <span>{`It has no ${one}s yet`}</span>
            </Line>
          )}
        </Lines>
      )}
      {made && (
        <ShownOnce
          title={`${made.name} is made`}
          all={made.api_key ? [{ name: "Key", value: made.api_key }] : [{ name: "User", value: made.username ?? "", open: true }, { name: "Password", value: made.password ?? "" }]}
          done={() => keep(undefined)}
        >
          <CopyButton className="ls-button" label="Copy as .env" secret={async () => snippet("env", c, accessOf(made))} />
        </ShownOnce>
      )}
      {can.contents && !made && <New user={user} made={(k, name) => (keep(k, { name: `The ${one} ${name}`, end: () => searchApi.revokeKey(c.id, k.id).then(() => set((was) => was?.filter((o) => o.id !== k.id))) }), keys && void show())} />}
      {no}
    </Setting>
  );
}

function New({ user, made }: { user: boolean; made: (k: NewSearchKey, name: string) => void }) {
  const { cluster: c } = useSearch();
  const [access, allow] = useState<KeyAccess>("data");
  const [expires, until] = useState(0);
  const named = access === "data" || access === "read" || access === "append";
  return (
    <AddForm
      label={user ? "Make a user" : "Make a key"}
      verb={user ? "Make the user" : "Make the key"}
      busy="Making it"
      under={MAY[access][1]}
      send={async (said) => {
        const indexes = named ? namesIn(said("indexes")) : [];
        if (!said("name")) return "Say what it's for, as the app's name.";
        if (access === "append" && !indexes.length) return "Name the indexes it may add to.";
        made(await searchApi.createKey(c.id, said("name"), access, expires || undefined, indexes.length ? indexes : undefined), said("name"));
      }}
    >
      <Row name="For">
        <Input name="name" label="What it's for" placeholder="shop" maxLength={200} autoFocus data-words="" />
      </Row>
      <Row name="It may">
        <Pick label="What it may do" value={access} options={(Object.keys(MAY) as KeyAccess[]).filter((a) => !user || forOpenSearch(a)).map((a) => [a, MAY[a][0]] as const)} onChange={allow} />
      </Row>
      {named && (
        <Row name="Indexes">
          <Input name="indexes" label="Indexes it reaches" placeholder={access === "append" ? "app-logs" : "Every index, or products, logs-*"} />
        </Row>
      )}
      <Row name="How long">
        <Pick label="How long it works" value={expires} options={EXPIRES} onChange={until} />
      </Row>
    </AddForm>
  );
}
