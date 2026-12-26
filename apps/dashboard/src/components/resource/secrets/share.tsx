import { useState } from "react";
import { X } from "lucide-react";
import { useLeaveGuard } from "@/lib/drafts";
import { noticeFailed, showNotice } from "@/lib/notice";
import { copySecret } from "@/lib/clipboard";
import { toDo } from "@/lib/reauth";
import { SecretsError } from "@/lib/secrets-api";
import { sealShare, shareLink } from "@/lib/secrets-share";
import { Pick as Choose } from "../settings";
import { Typed } from "../values";
import { useApi } from "./data";
import type { Room } from "./one";
import { confirmAction } from "@/components/confirm-dialog";
import { many } from "./words";
import { useShownOnce } from "../here";

const lasting = [
  [60, "1 hour"],
  [1440, "1 day"],
  [10080, "7 days"],
] as const;
const views = [1, 2, 3, 5, 10].map((n) => [n, n === 1 ? "Once" : `${n} times`] as const);

/**
 * A link for somebody without an account here. The value is encrypted in this browser: roll keeps what
 * can't be read without the link, and the link is only here, until this is closed.
 */
export function Share({ room: { of, project, s }, close }: { room: Pick<Room, "of" | "project"> & { /** Which secret; without one it's whatever is typed. */ s?: Room["s"] }; close: () => void }) {
  const api = useApi(project.id);
  const from = of.envs.filter((e) => s?.cells[e.slug] && of.opens(e.slug));
  const [typed, type] = useState("");
  useLeaveGuard(!!typed);
  const what = s?.key ?? "a value";
  const [env, setEnv] = useState(from[0]?.slug ?? "");
  const [lasts, setLasts] = useState<number>(1440);
  const [opens, setOpens] = useState(1);
  const [note, setNote] = useState("");
  const [made, setMade] = useShownOnce<{ id: string; link: string }>("the link");
  const [busy, setBusy] = useState(false);

  const ready = !busy && (s ? !!env : !!typed);
  const make = async () => {
    if (!ready) return;
    setBusy(true);
    try {
      const { value, problems } = s ? await toDo(`Share ${what} by a link`, () => api.value(env, s.key, s.path)) : { value: typed, problems: [] };
      if (problems.length) throw new Error(problems[0].problem);
      const sealed = sealShare(value);
      const share = await toDo(`Share ${what} by a link`, () => api.createShare({ ciphertext: sealed.ciphertext, note: note.trim() || undefined, views: opens, ttl_minutes: lasts, ...(s && { from: { environment: env, path: s.path, key: s.key } }) }));
      type("");
      setMade({ id: share.id, link: shareLink(location.origin, share.id, sealed.key) }, { name: `The link to ${what}`, end: () => api.revokeShare(share.id) });
    } catch (e) {
      if (e instanceof SecretsError && e.code === "reveal_approval_required") showNotice({ text: `Somebody has to let you see ${what} first. Press the eye to ask`, error: true });
      else noticeFailed("Couldn't make a link", e);
    }
    setBusy(false);
  };
  const back = async () => {
    if (!(await confirmAction("Take the link back? Whoever has it can't open it any more, and it can't be brought back.", { action: "Take it back", danger: true }))) return;
    try {
      await api.revokeShare(made!.id);
      showNotice({ text: "The link doesn't open any more" });
      close();
    } catch (e) {
      noticeFailed("Couldn't take it back", e);
    }
  };
  const copy = () => void copySecret(Promise.resolve(made!.link)).then(() => showNotice({ text: "Link copied" }), (e) => noticeFailed("Couldn't copy it", e));
  return (
    <form
      className="sk-box"
      aria-label={`Share ${what} by a link`}
      onSubmit={(e) => {
        e.preventDefault();
        void make();
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        close();
      }}
    >
      <div className="sk-box-head">
        <b>{s ? "Share by a link" : "Share something by a link"}</b>
        <button type="button" className="sk-button sk-icon" aria-label="Close sharing" onClick={close}>
          <X />
        </button>
      </div>
      {made ? (
        <>
          <div className="sk-line">
            <code title="The link">{made.link}</code>
            <button type="button" className="sk-button" autoFocus onClick={copy}>
              Copy
            </button>
          </div>
          <p>
            Copy the link now, you won't see it again. It opens {opens === 1 ? "once" : many(opens, "time")}, within {lasting.find(([m]) => m === lasts)![1]}.
          </p>
          <div className="sk-actions">
            <button type="button" className="sk-button sk-start" onClick={() => void back()}>
              Take it back
            </button>
          </div>
        </>
      ) : (
        <>
          {!s && <Typed auto value={typed} set={type} label="What to share" placeholder="A password, a key, anything" enter={() => void make()} />}
          <span className="sk-typed">
            <input autoFocus={!!s} aria-label="Note" value={note} maxLength={1000} placeholder="A note for whoever opens it" data-words onChange={(e) => setNote(e.target.value)} />
          </span>
          <div className="sk-where">
            {from.length > 1 && <Choose label="Value from" value={env} options={from.map((e) => [e.slug, e.name] as const)} onChange={setEnv} />}
            <Choose label="How often it opens" value={opens} options={views} onChange={setOpens} />
            <Choose label="How long it works" value={lasts} options={lasting} onChange={setLasts} />
          </div>
          <div className="sk-actions">
            <button className="sk-button sk-primary" disabled={!ready}>
              {busy ? "Making it…" : "Make a link"}
            </button>
          </div>
        </>
      )}
    </form>
  );
}
