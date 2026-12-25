import { useEffect, useMemo, useState, type FormEvent } from "react";
import { esJson, searchApi, type InferenceSecrets } from "@/lib/search-api";
import { secretsApi, type Environment, type Secret } from "@/lib/secrets-api";
import { Beside } from "../beside";
import { Choice, Pick } from "../settings";
import { Button } from "../states";
import { useSearch, why } from "./data";
import { refusedBy, sentTo, type Endpoint } from "./models";
import { asksOf, configOf, DOES, ID, idFor, keyed, PROVIDERS, type Asks } from "./providers";
import { forget, useTyped } from "./typed";

/** One shared by everybody, that people may read and that stays: roll secrets passes on no other. */
const usable = (k: Secret) => k.type === "shared" && !k.tags.includes("sensitive") && k.link?.mode !== "dynamic";

/** What a provider asks for. Nothing typed here is kept: it's read from the form when it's sent. */
export function AskFor({ all, first }: { all: readonly Asks[]; /** The first one has the keyboard when it opens. */ first?: boolean }) {
  return all.map((a, i) => (
    <label key={a.key}>
      <span>
        {a.name}
        {a.optional && <small> if you need it</small>}
      </span>
      {a.many ? <textarea autoFocus={first && !i} name={a.key} className="ls-text" rows={4} autoComplete="off" spellCheck={false} /> : <input autoFocus={first && !i} name={a.key} className="ls-text" type={a.secret ? "password" : "text"} autoComplete={a.secret ? "new-password" : "off"} autoCapitalize="none" spellCheck={false} inputMode={a.number ? "numeric" : undefined} placeholder={a.example} defaultValue={a.value} />}
      {a.hint && <small>{a.hint}</small>}
    </label>
  ));
}

export function NewModel({ taken, keys, close, made }: { taken: readonly string[]; keys?: InferenceSecrets; close: () => void; made: (id: string) => Promise<void> }) {
  const { cluster: c } = useSearch();
  // roll's own does the searching by meaning, so what's missing first is one that answers.
  const [does, set] = useTyped(c.id, "model", "does", () => "chat_completion");
  const [provider, from] = useTyped(c.id, "model", "provider", () => "openai");
  const [model, type] = useTyped(c.id, "model", "model", () => PROVIDERS.openai!.does.chat_completion!);
  const [name, call] = useTyped<string | undefined>(c.id, "model", "name", () => undefined);
  const [stored, store] = useState(false);
  const [secret, choose] = useState<{ project: string; environment: string; key: string }>();
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const p = PROVIDERS[provider]!;
  const can = Object.entries(PROVIDERS).filter(([, p]) => does in p.does);
  const passes = keyed(provider) && !!keys;
  const id = name ?? idFor(provider, model, taken);
  const change = (does: string, provider: string) => {
    const to = does in PROVIDERS[provider]!.does ? provider : Object.entries(PROVIDERS).find(([, p]) => does in p.does)![0];
    set(does);
    from(to);
    type(PROVIDERS[to]!.does[does]!);
    say("");
  };
  const send = async (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    if (busy) return;
    const form = new FormData(e.currentTarget);
    const by = passes && stored;
    if (!ID.test(id)) return say("Its name has small letters, digits, dots, dashes and underscores, and begins and ends with a letter or a digit.");
    if (taken.includes(id)) return say(`There's already a model called ${id}.`);
    const built = configOf({ provider, does, model, stored: by, said: (k) => String(form.get(k) ?? "") });
    if ("no" in built) return say(built.no);
    if (by && !secret?.key) return say("Choose the key in roll secrets.");
    work(true);
    say("");
    try {
      if (by) await searchApi.createInferenceFromSecret(c.id, { inference_id: id, task_type: does, config: built.config, secret: secret! });
      else await esJson(c.id, "PUT", `/_inference/${does}/${encodeURIComponent(id)}`, built.config);
      forget(c.id, "model");
      await made(id);
    } catch (e) {
      say(refusedBy(sentTo(built.config as unknown as Endpoint), why(e)));
      work(false);
    }
  };
  return (
    <Beside title="Add a model" close={close}>
      <form className="se-apps se-model" onSubmit={send} onChange={() => wrong && say("")}>
        <div className="se-set">
          <span>It should</span>
          <Pick label="What it should do" value={does} options={Object.entries(DOES).map(([d, [, does]]) => [d, does] as const)} onChange={(d) => change(d, provider)} />
        </div>
        {does === "text_embedding" && <p>roll&apos;s own does this without a key. Add another if your texts were already worked out with it, or if you want to compare them.</p>}
        <div className="se-set">
          <span>Whose</span>
          <Pick label="Whose" value={provider} options={can.map(([k, p]) => [k, p.name] as const)} onChange={(to) => change(does, to)} />
        </div>
        {p.model && (
          <label>
            Model
            <input className="ls-text" autoFocus value={model} spellCheck={false} autoCapitalize="none" autoComplete="off" onChange={(e) => type(e.target.value)} />
            {p.named && <small>{p.named}</small>}
          </label>
        )}
        {passes && <Choice label="Where its key comes from" value={stored ? "secret" : "typed"} options={[["typed", "Type its key"], ["secret", "From roll secrets"]]} onChange={(v) => (store(v === "secret"), say(""))} />}
        {passes && stored && <FromSecrets keys={keys} choose={choose} />}
        <AskFor key={`${provider} ${does} ${stored}`} all={asksOf(provider, does, passes && stored)} />
        <label>
          What it&apos;s called here
          <input className="ls-text" value={id} spellCheck={false} autoCapitalize="none" autoComplete="off" onChange={(e) => call(e.target.value.toLowerCase().replace(/\s+/g, "-"))} />
        </label>
        {wrong && <p role="alert">{wrong}</p>}
        <div>
          <Button type="submit" data-main disabled={busy}>
            {busy ? "Trying it" : "Add it"}
          </Button>
          <Button type="button" onClick={close}>
            Cancel
          </Button>
        </div>
        <p>{`It's asked something short first, so a wrong key shows now.${passes && stored ? "" : " The key is sealed, and nobody can read it again."}`}</p>
      </form>
    </Beside>
  );
}

/** A key of the project's secrets, by its name. Its value never comes here. */
function FromSecrets({ keys, choose }: { keys: InferenceSecrets; choose: (s: { project: string; environment: string; key: string } | undefined) => void }) {
  const [project, at] = useState(keys.projects[0]?.id ?? "");
  const [envs, set] = useState<Environment[]>();
  const [env, go] = useState("");
  const [all, put] = useState<Secret[]>();
  const [key, take] = useState("");
  const [wrong, say] = useState("");
  const secrets = useMemo(() => secretsApi(project), [project]);
  useEffect(() => {
    if (!project) return;
    let here = true;
    set(undefined);
    go("");
    secrets.environments().then(
      (l) => {
        if (!here) return;
        const own = l.filter((e) => e.kind === "standard");
        set(own);
        go((own.find((e) => e.slug === "production") ?? own[0])?.slug ?? "");
      },
      (e) => here && say(why(e)),
    );
    return () => void (here = false);
  }, [project, secrets]);
  useEffect(() => {
    put(undefined);
    take("");
    choose(undefined);
    if (!env) return;
    let here = true;
    secrets.secrets(env).then(
      (l) => here && put(l.filter(usable).sort((a, b) => a.key.localeCompare(b.key))),
      (e) => here && say(why(e)),
    );
    return () => void (here = false);
  }, [env, secrets]);
  if (!keys.projects.length) return <p>No project whose secrets you may read has this cluster on its canvas.</p>;
  return (
    <>
      <div className="se-set">
        <span>Its key</span>
        {keys.projects.length > 1 && <Pick label="Project" value={project} options={keys.projects.map((p) => [p.id, p.name] as const)} onChange={at} />}
        {!!envs?.length && <Pick label="Environment" value={env} options={envs.map((e) => [e.slug, e.name] as const)} onChange={go} />}
        {!!all?.length && (
          <Pick
            label="Key"
            value={key}
            options={[...(key ? [] : [["", "Choose it"] as const]), ...all.map((k) => [k.key, k.key] as const)]}
            onChange={(k) => {
              take(k);
              choose(k ? { project, environment: env, key: k } : undefined);
            }}
          />
        )}
      </div>
      {wrong ? <p role="alert">{wrong}</p> : <p>{all && !all.length ? "There's no key there that can be passed on. Put it into the project's secrets first." : "When its value changes there, the model gets the new one by itself."}</p>}
    </>
  );
}
