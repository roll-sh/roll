/**
 * `/request/<token>`: somebody asked for values through roll secrets (docs/secrets.md, "Asking for a value"). Public,
 * with no sign-in and no operator headers. It shows who asked, their note and the names, nothing else about the
 * project. The browser seals each value to the request's own key before anything is sent, and nothing is shown back.
 */
import { useId, useState } from "react";
import { Eye, EyeOff } from "lucide-react";
import { answerRequest, RequestGone, sealAnswer, type ValuePeek } from "@/lib/secrets-ask";
import { Ended, moreTime, Note, Outside } from "./shell";

export function RequestPage({ token, peek, now }: { token: string; peek: ValuePeek; now: number }) {
  const [values, setValues] = useState<Record<string, string>>({});
  const [state, setState] = useState<"typing" | "sending" | "sent" | "gone">("typing");
  const [wrong, setWrong] = useState("");
  const several = peek.keys.length > 1;
  const them = several ? "them" : "it";
  // As roll knows them. Somebody with the server's own key has no name.
  const by = peek.asked_by && peek.asked_by !== "the operator" ? peek.asked_by : null;
  const who = by ?? "Somebody";
  const ready = peek.keys.every((k) => values[k]?.length);

  const send = async () => {
    if (!ready || state === "sending") return;
    setState("sending");
    setWrong("");
    try {
      await answerRequest(token, await sealAnswer(peek.id, peek.public_key, values));
      setValues({});
      setState("sent");
    } catch (e) {
      if (e instanceof RequestGone) return setState("gone");
      // What fetch itself says ("Failed to fetch") helps nobody.
      setWrong(e instanceof TypeError || !(e instanceof Error) ? "roll didn't answer. Try again." : `${e.message[0].toUpperCase()}${e.message.slice(1).replace(/\.$/, "")}.`);
      setState("typing");
    }
  };

  if (state === "gone") return <RequestGonePage />;
  if (state === "sent")
    return (
      <Outside state="success">
        <h1>{by ? `${by} has ${them}` : "Sent"}</h1>
        <p role="status">You can close this page. Nothing you typed was kept here.</p>
      </Outside>
    );
  return (
    <Outside state={state === "sending" ? "thinking" : "idle"}>
      <h1>
        {who} needs {several ? `${peek.keys.length} values` : "a value"} from you
      </h1>
      {peek.project && (
        <p className="ou-from">
          For <b>{peek.project}</b>
        </p>
      )}
      {peek.note && <Note by={by ?? "They"}>{peek.note}</Note>}
      <form
        onSubmit={(e) => {
          e.preventDefault();
          void send();
        }}
      >
        {peek.keys.map((k, i) => (
          <Field key={k} name={k} first={!i} value={values[k] ?? ""} set={(v) => setValues((all) => ({ ...all, [k]: v }))} />
        ))}
        {wrong && (
          <p role="alert" className="ou-wrong">
            {wrong}
          </p>
        )}
        <button className="ou-main" disabled={!ready || state === "sending"}>
          {state === "sending" ? "Sending" : by ? `Send to ${by}` : "Send"}
        </button>
      </form>
      <p className="ou-know">Only send this if you know {by ?? "who asked"}.</p>
      <p>
        Your browser encrypts {them} before sending. The link works for {moreTime(peek.expires_at, now)}.
      </p>
    </Outside>
  );
}

function Field({ name, first, value, set }: { name: string; first: boolean; value: string; set: (v: string) => void }) {
  const [seen, see] = useState(false);
  const id = useId();
  return (
    <div className="ou-field">
      <label htmlFor={id}>{name}</label>
      <span>
        <textarea id={id} autoFocus={first} rows={1} value={value} data-covered={(!seen && !!value) || undefined} onChange={(e) => set(e.target.value)} placeholder="Paste it here" spellCheck={false} autoComplete="off" autoCorrect="off" autoCapitalize="off" data-1p-ignore />
        {value && (
          <button type="button" onClick={() => see(!seen)} title={seen ? "Hide" : "Show"} aria-label={`${seen ? "Hide" : "Show"} ${name}`}>
            {seen ? <EyeOff /> : <Eye />}
          </button>
        )}
      </span>
    </div>
  );
}

/** One that's gone (answered, ended, taken back), or never was. */
export function RequestGonePage() {
  return <Ended title="This link doesn't take answers anymore">It was answered, it ended, or it was taken back. Ask whoever sent it for a new one.</Ended>;
}
