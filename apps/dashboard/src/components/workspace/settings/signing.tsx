import { useRef, useState } from "react";
import { appsApi } from "@/lib/apps-api";
import { saving, setKnown, useKnown } from "@/lib/known";
import { onlyMine } from "@/lib/only-mine";
import { toDo } from "@/lib/reauth";
import { AddButton, Choice, Line, Lines, Setting } from "../../resource/settings";
import { Field, InPlace, Is, Unread } from "../../resource/service/settings-parts";
import { CopyText, type Of } from "./parts";

type Rule = Awaited<ReturnType<typeof appsApi.signing>>;
type Which = Pick<Rule, "keys" | "required">;
/** As many as the server keeps (`MAX_KEYS`, crates/apps-control/src/signing.rs). */
const MOST = 10;

const PEM = /-----BEGIN PUBLIC KEY-----([A-Za-z0-9+/=\s]+)-----END PUBLIC KEY-----/g;
const inside = (pem: string) => pem.replace(/-----[A-Z ]+-----/g, "").replace(/\s+/g, "");
/** The keys in what somebody pasted, each once and in lines again: a field takes those away. Nothing when there's anything else in it. */
export function keysIn(text: string): string[] {
  const all = [...text.matchAll(PEM)].map(([, base64]) => base64.replace(/\s+/g, ""));
  if (text.replace(PEM, "").trim()) return [];
  return [...new Set(all)].map((base64) => `-----BEGIN PUBLIC KEY-----\n${base64.match(/.{1,64}/g)!.join("\n")}\n-----END PUBLIC KEY-----`);
}
/** Its end: all of them start alike. */
const short = (pem: string) => "…" + inside(pem).slice(-20);

/** Which images its apps may run that weren't built by roll, and the key roll signs its own builds with. */
export function Signing({ project, may, kept }: Of) {
  const path = `/v1/apps/projects/${encodeURIComponent(project.id)}/signing`;
  const heard = useKnown<Rule>(path);
  /** "Only signed ones" was picked, and there's no key yet. */
  const [asks, ask] = useState<"signed" | "key">();
  const file = useRef<HTMLInputElement>(null);
  const rule = heard.value;
  if (!rule) return heard.error ? <Unread name="Which images may run" again={() => void heard.again()} /> : <Setting name="Which images may run" />;
  const { keys, required } = rule;
  const only = required && keys.length > 0;

  /** Sent whole. What somebody else took out or added meanwhile stays that way. */
  const go = async (from: Which, to: Which) => {
    setKnown<Rule>(path, (now) => ({ ...now, ...to }));
    await saving(path, () =>
      toDo("Change which images may run", async () => {
        const now = await appsApi.signing(project.id);
        const all = onlyMine(from.keys, to.keys, now.keys);
        if (all.length > MOST) throw new Error(`Somebody added keys too, and there can be ${MOST}`);
        const next = { keys: all, required: to.required === from.required && now.keys.length ? now.required : to.required };
        if (all.length) await appsApi.setSigning(project.id, next);
        else if (now.keys.length) await appsApi.deleteSigning(project.id);
        setKnown<Rule>(path, () => ({ ...now, ...next }));
      }),
    );
  };
  const was: Which = { keys, required };
  const change = (to: Partial<Which>, say: string) => void kept.save(() => go(was, { ...was, ...to }), { say, undo: () => go({ ...was, ...to }, was), back: () => setKnown<Rule>(path, (now) => ({ ...now, ...was })) });
  const add = async (text: string) => {
    const found = keysIn(text);
    if (!found.length) return "That's no public key. It starts with -----BEGIN PUBLIC KEY-----";
    const more = found.filter((k) => !keys.some((o) => inside(o) === inside(k)));
    if (!more.length) return "It's there already";
    if (keys.length + more.length > MOST) return `There can be ${MOST}`;
    const to = { keys: [...keys, ...more], required: asks === "signed" || (keys.length > 0 && required) };
    // It's said here when it isn't taken.
    try {
      await go(was, to);
    } catch (e) {
      setKnown<Rule>(path, (now) => ({ ...now, ...was }));
      throw e;
    }
    kept.keep(asks === "signed" ? "Only signed images deploy now" : more.length > 1 ? `${more.length} keys added` : "Key added", () => void kept.save(() => go(to, was), { say: "Undone" }));
  };

  return (
    <>
      <Setting
        name="Which images may run"
        hint={only || asks === "signed" ? "One that none of these keys signed doesn't deploy. What roll builds always does." : keys.length ? "Every image deploys. The keys are kept." : "Every image deploys."}
        control={
          may ? (
            <Choice
              label="Which images may run"
              value={only || asks === "signed" ? "signed" : "all"}
              options={[
                ["all", "All"],
                ["signed", "Only signed ones"],
              ]}
              onChange={(v) => {
                if (v === "all") return only ? change({ required: false }, "Every image deploys now") : ask(undefined);
                if (keys.length) return change({ required: true }, "Only signed images deploy now");
                ask("signed");
              }}
            />
          ) : (
            <Is>{only ? "Only signed ones" : "All"}</Is>
          )
        }
      >
        {(keys.length > 0 || (may && asks)) && (
          <>
            {keys.length > 0 && (
              <Lines>
                {keys.map((k, i) => (
                  <Line
                    key={inside(k)}
                    label={`Take key ${i + 1} out`}
                    remove={may ? () => change({ keys: keys.filter((o) => o !== k) }, keys.length > 1 ? `Key ${i + 1} doesn't count any more` : only ? "Every image deploys now" : "The key is gone") : undefined}
                  >
                    {/* A deploy's log names the key by it. */}
                    <b>Key {i + 1}</b>
                    <span className="ls-gap" />
                    <CopyText text={k} shown={short(k)} what={`key ${i + 1}`} />
                  </Line>
                ))}
              </Lines>
            )}
            {may &&
              (asks ? (
                <InPlace save={(said) => add(said("key"))} close={() => ask(undefined)} under="The public key your images are signed with. cosign keeps it in cosign.pub.">
                  <Field name="key" says="-----BEGIN PUBLIC KEY-----" wide autoFocus required />
                  <button type="button" className="ls-button" onClick={() => file.current?.click()}>
                    Choose the file
                  </button>
                  <input
                    ref={file}
                    type="file"
                    accept=".pub,.pem,text/plain"
                    multiple
                    hidden
                    aria-label="The key's file"
                    onChange={async (e) => {
                      const field = e.currentTarget.form!.elements.namedItem("key") as HTMLInputElement;
                      const text = (await Promise.all([...(e.currentTarget.files ?? [])].map((f) => f.text()))).join("\n");
                      if (!text.trim()) return;
                      field.value = text.replace(/\s*\n\s*/g, " ").trim();
                      field.form!.requestSubmit();
                    }}
                  />
                </InPlace>
              ) : (
                keys.length < MOST && <AddButton onClick={() => ask("key")}>Add a key</AddButton>
              ))}
          </>
        )}
      </Setting>
      <Setting name="roll's own key" hint="roll signs where each of its builds came from. With this key anybody can check that." control={<CopyText text={rule.roll_key} shown={short(rule.roll_key)} what="roll's own key" />} />
    </>
  );
}
