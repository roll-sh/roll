/**
 * `/share/<id>`: a value somebody shared (docs/secrets.md, "Sharing a value once"). Public, with no sign-in and no
 * operator headers. Loading the page uses nothing up; the button opens it (a `POST`), and the browser decrypts it
 * with the key in the link's fragment, which never reaches a server. Leaving the page forgets the value.
 */
import { useEffect, useState } from "react";
import { Check, Copy } from "lucide-react";
import { copySecret } from "@/lib/clipboard";
import { openSealed, openShare, ShareGone, shareKey, type SharePeek } from "@/lib/secrets-share";
import { Ended, moreTime, Note, Outside } from "./shell";

type State = { at: "closed" | "opening" } | { at: "open"; value: string; left: number } | { at: "failed" | "locked" | "gone" };

export function SharePage({ id, peek, now }: { id: string; peek: SharePeek; now: number }) {
  // The key is in the fragment, which only the browser sees: unknown until mounted.
  const [key, setKey] = useState<Uint8Array | null | undefined>(undefined);
  const [state, setState] = useState<State>({ at: "closed" });
  const [copied, setCopied] = useState<"no" | "yes" | "failed">("no");
  useEffect(() => setKey(shareKey(location.hash)), []);

  // The only chance to have it: closing the tab without a copy asks first.
  const last = state.at === "open" && state.left === 0 && copied !== "yes";
  useEffect(() => {
    if (!last) return;
    const ask = (e: BeforeUnloadEvent) => e.preventDefault();
    window.addEventListener("beforeunload", ask);
    return () => window.removeEventListener("beforeunload", ask);
  }, [last]);

  const open = async () => {
    if (!key || state.at === "opening") return;
    setState({ at: "opening" });
    try {
      const { ciphertext } = await openShare(id);
      // That open is used either way. The key leaves the address, so going back can't show it.
      history.replaceState(history.state, "", location.pathname);
      try {
        setState({ at: "open", value: openSealed(ciphertext, key), left: Math.max(0, peek.views_left - 1) });
      } catch {
        setState({ at: "locked" });
      }
    } catch (e) {
      setState({ at: e instanceof ShareGone ? "gone" : "failed" });
    }
  };

  if (state.at === "gone") return <ShareGonePage />;
  if (state.at === "locked") return <Ended title="This link's key doesn't fit">What came can't be opened with it, and one opening is used up now. Ask whoever sent it for a new link.</Ended>;
  if (state.at === "open")
    return (
      <Outside state="success">
        <h1>Here it is</h1>
        <pre className="ou-value" tabIndex={0} aria-label="The secret">
          {state.value}
        </pre>
        <button
          className="ou-main"
          autoFocus
          onClick={() =>
            void copySecret(state.value).then(
              () => setCopied("yes"),
              () => setCopied("failed"),
            )
          }
        >
          {copied === "yes" ? <Check /> : <Copy />}
          {copied === "yes" ? "Copied" : "Copy"}
        </button>
        <p role="status">
          {copied === "yes" ? "It stays in your clipboard for 90 seconds. " : copied === "failed" ? "Your browser didn't copy it. Select it above. " : ""}
          {state.left ? `The link can be opened ${state.left === 1 ? "once more" : `${state.left} more times`}, for ${moreTime(peek.expires_at, now)}.` : "The link is used up. Once you close this page, it's gone."}
        </p>
      </Outside>
    );

  const opening = state.at === "opening";
  return (
    <Outside state={opening ? "thinking" : "idle"}>
      <h1>Somebody sent you a secret</h1>
      {peek.note && <Note by="They">{peek.note}</Note>}
      {key === null ? (
        <p role="alert" className="ou-wrong">
          A piece of this link is missing at the end, so it can't be opened. It wasn't used up. Copy the whole link again, or ask whoever sent it.
        </p>
      ) : (
        <>
          <button className="ou-main" disabled={!key || opening} onClick={() => void open()}>
            {opening ? "Opening" : state.at === "failed" ? "Try again" : "Open it"}
          </button>
          {state.at === "failed" ? (
            <p role="alert" className="ou-wrong">
              roll didn't answer. If trying again says the link is used up, ask whoever sent it for a new one.
            </p>
          ) : (
            <p>
              {peek.views_left === 1 ? "It opens once. Open it when you're ready to save it." : `It can be opened ${peek.views_left} more times.`} The link works for {moreTime(peek.expires_at, now)}.
            </p>
          )}
        </>
      )}
    </Outside>
  );
}

/** One that's gone, or never was: roll answers both alike. */
export function ShareGonePage() {
  return <Ended title="This link doesn't open anymore">It was used up, it ended, or it was taken back. Ask whoever sent it for a new one.</Ended>;
}
