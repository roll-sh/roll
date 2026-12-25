import { useState } from "react";
import { X } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { copySecret } from "@/lib/clipboard";
import { useKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import type { ValueRequest } from "@/lib/secrets-api";
import { requestLink } from "@/lib/secrets-ask";
import { usePageAddress } from "../address";
import { Pick } from "../settings";
import { Unread } from "../values";
import { useCame } from "./came";
import { idOf, pathOf, read, useApi } from "./data";
import { startsIn } from "./into";
import { keyWrong } from "./links";
import { InForm, Labelled, Text, type In } from "./ways-in";
import { useWho } from "./who";
import { listed, many, when } from "./words";
import { useShownOnce } from "../here";

const lasting = [[1440, "1 day"], [10080, "7 days"], [43200, "30 days"]] as const;
const answers = [1, 2, 3, 5, 10].map((n) => [n, n === 1 ? "Once" : `${n} times`] as const);
const keysOf = (typed: string) => [...new Set(typed.split(/[\s,]+/).filter(Boolean))];

/** A link that takes a value in, for somebody who has it and no account here. What they send is locked in their browser. */
export function AskOutside({ of, project, can, path, back }: In) {
  const api = useApi(project.id);
  const who = useWho();
  const { asked } = usePageAddress();
  const at = `${pathOf(project.id)}/value-requests`;
  const sent = useKnown<ValueRequest[]>(at, { every: 30_000, read: () => read(at) });
  const [names, setNames] = useState("");
  const [note, setNote] = useState("");
  const [env, setEnv] = useState(startsIn(project.id, of.mine, asked.env)[0] ?? of.mine[0]?.slug);
  const [days, setDays] = useState<number>(10080);
  const [often, setOften] = useState<number>(1);
  /** The link is here until this is closed, and nowhere afterwards. */
  const [made, setMade] = useShownOnce<ValueRequest & { link: string }>("the link");
  const keys = keysOf(names);
  const came = useCame(project.id, of.secrets);
  /** An answer couldn't be kept: its link gives the value. */
  const linked = (k: string) => {
    const link = of.secrets.find((s) => s.id === idOf(path, k))?.cells[env]?.link;
    return link && link.mode !== "managed" ? `${k} comes from ${came.name(link)} there. Ask for another one` : undefined;
  };
  const wrong = keys.length > 20 ? "20 at most" : keys.map((k) => keyWrong(k, []) ?? linked(k)).find(Boolean);
  const nameOf = (slug: string) => of.envs.find((e) => e.slug === slug)?.name ?? slug;
  const waits = of.envs.find((e) => e.slug === env);

  const make = async () => {
    if (!keys.length || wrong || !env) return;
    try {
      const r = await toDo(`Ask somebody for ${listed(keys)}`, () => api.createValueRequest(env, path, { keys, note: note.trim() || undefined, ttl_minutes: days, answers: often }));
      setMade({ ...r, link: r.link ?? requestLink(location.origin, r.token) }, { name: `The link that asks for ${listed(keys)}`, end: () => api.cancelValueRequest(r.id).then(sent.again) });
      void sent.again();
    } catch (e) {
      noticeFailed("Couldn't make a link", e);
    }
  };
  const stop = async (r: ValueRequest) => {
    if (!(await confirmAction(`Take back the link for ${listed(r.keys)}? Whoever has it can't send anything any more.`, { action: "Take it back", danger: false }))) return;
    try {
      await api.cancelValueRequest(r.id);
      showNotice({ text: "The link doesn't work any more" });
      if (made?.id === r.id) setMade(undefined);
    } catch (e) {
      noticeFailed("Couldn't take it back", e);
    }
    void sent.again();
  };
  const open = (sent.value ?? []).filter((r) => r.open);
  return (
    <InForm back={back} save={make}>
        {(busy) => (
          <>
            {made ? (
              <div className="sk-made" role="status">
                <div className="sk-line">
                  <code title="The link">{made.link}</code>
                  <button type="button" className="sk-button" autoFocus onClick={() => void copySecret(Promise.resolve(made.link)).then(() => showNotice({ text: "Link copied" }), (e) => noticeFailed("Couldn't copy it", e))}>
                    Copy
                  </button>
                </div>
                <p className="sk-note">
                  Copy it now, you won't see it again. Whoever opens it types {listed(made.keys)} and sees nothing else of {project.name}.
                </p>
                <div className="sk-actions">
                  <button type="button" className="sk-button sk-start" onClick={() => (setMade(undefined), setNames(""), setNote(""))}>
                    Ask for another
                  </button>
                </div>
              </div>
            ) : (
              <>
                <Text label="Name" value={names} set={setNames} auto placeholder="KLARNA_PASSWORD" wrong={wrong} />
                <Text label="What to tell them" value={note} set={(v) => setNote(v.slice(0, 1000))} words placeholder="Under Settings, API access" />
                <Labelled label="Goes into">
                  <Pick label="Goes into" value={env} options={of.mine.map((e) => [e.slug, e.name] as const)} onChange={setEnv} />
                </Labelled>
                <Labelled label="The link works">
                  <div className="sk-where">
                    <Pick label="How often it works" value={often} options={answers} onChange={setOften} />
                    <Pick label="How long it works" value={days} options={lasting.map(([m, name]) => [m, `Within ${name}`] as const)} onChange={setDays} />
                  </div>
                </Labelled>
                {waits && waits.approvals > 0 && <p className="sk-note">What they send waits for approval in {waits.name}.</p>}
                <div className="sk-actions">
                  <button className="sk-button sk-primary" disabled={busy || !keys.length || !!wrong || !env}>
                    {busy ? "Making it…" : "Make a link"}
                  </button>
                </div>
              </>
            )}
            {sent.error && !sent.value && <Unread what="who was asked" error={sent.error} again={sent.again} />}
            {open.length > 0 && (
              <section className="sk-sent">
                <h3>Not answered yet</h3>
                {open.map((r) => (
                  <div key={r.id} className="sk-offer">
                    <div>
                      <code title={listed(r.keys)}>{r.keys.length > 2 ? `${r.keys[0]} and ${r.keys.length - 1} more` : listed(r.keys)}</code>
                      <p>
                        {nameOf(r.environment)}, asked by {who(r.created_by)}. Ends {when(r.expires_at)}
                        {r.answers_left > 1 && `, ${many(r.answers_left, "answer")} left`}
                      </p>
                    </div>
                    {(can.manage || who(r.created_by) === "you") && (
                      <button type="button" className="sk-button sk-icon" title="Take it back" aria-label={`Take back the link for ${listed(r.keys)}`} onClick={() => void stop(r)}>
                        <X />
                      </button>
                    )}
                  </div>
                ))}
              </section>
            )}
          </>
        )}
    </InForm>
  );
}
