import { useEffect, useId, useRef, useState } from "react";
import { Timer } from "lucide-react";
import type { Totp } from "@/lib/secrets-api";
import { noticeFailed } from "@/lib/notice";
import { CopyValue, useCovered } from "../values";

const spaced = (code: string) => (code.length === 6 ? `${code.slice(0, 3)} ${code.slice(3)}` : code);

/** The key of a one-time code: the code it gives now, and whether one from somebody's app matches, so a mistake shows while it's set up. */
export function OneTime({ where, load, check }: { where: string; load?: () => Promise<Totp>; check?: (code: string) => Promise<{ valid: boolean }> }) {
  const [shown, setShown] = useState<Totp | null>(null);
  const [now, setNow] = useState(0);
  const [asking, setAsking] = useState(false);
  const [checking, setChecking] = useState(false);
  const [code, setCode] = useState("");
  const [said, setSaid] = useState<{ ok: boolean; text: string }>();
  const back = useRef(false);
  const id = useId();
  useCovered(shown, () => setShown(null));
  useEffect(() => {
    if (!shown) return;
    const tick = () => (Date.now() < shown.expires_at ? setNow(Date.now()) : setShown(null));
    tick();
    const every = setInterval(tick, 500);
    return () => clearInterval(every);
  }, [shown]);

  const show = async () => {
    setAsking(true);
    await load!().then(setShown, (e) => noticeFailed("Couldn't get the code", e));
    setAsking(false);
  };
  const send = async () => {
    if (!/^\d{6,8}$/.test(code)) return setSaid({ ok: false, text: "A code has 6 to 8 digits" });
    setAsking(true);
    // One that matched counts as used, so a second try of it is a no too.
    await check!(code).then(
      (r) => setSaid(r.valid ? { ok: true, text: "It matches" } : { ok: false, text: "It doesn't match, or it was used already" }),
      (e) => setSaid({ ok: false, text: e instanceof Error ? e.message : String(e) }),
    );
    setCode("");
    setAsking(false);
  };
  const close = () => ((back.current = true), setChecking(false), setCode(""), setSaid(undefined));
  if (!load && !check) return null;
  return (
    <>
      <div className="sk-totp">
        {shown ? (
          <>
            <code>{spaced(shown.code)}</code>
            <span>{Math.max(1, Math.ceil((shown.expires_at - now) / 1000))} s left</span>
            <CopyValue label={`Copy the code in ${where}`} load={() => Promise.resolve(shown.code)} />
          </>
        ) : (
          load && (
            <button type="button" className="sk-link" disabled={asking} onClick={() => void show()}>
              <Timer />
              Show the code
            </button>
          )
        )}
        {check && !checking && (
          <button type="button" className="sk-link" autoFocus={back.current} onClick={() => setChecking(true)}>
            Check one from an app
          </button>
        )}
      </div>
      {checking && (
        <form
          className="sk-totp"
          onSubmit={(e) => {
            e.preventDefault();
            if (!asking) void send();
          }}
          onKeyDown={(e) => {
            if (e.key !== "Escape") return;
            e.preventDefault();
            e.stopPropagation();
            close();
          }}
        >
          <input
            className="sk-input"
            autoFocus
            value={code}
            onChange={(e) => (setCode(e.target.value.replace(/\D/g, "").slice(0, 8)), setSaid(undefined))}
            inputMode="numeric"
            autoComplete="off"
            placeholder="123456"
            aria-label={`A code for ${where}`}
            aria-invalid={said ? !said.ok : undefined}
            aria-describedby={said ? id : undefined}
          />
          <button className="sk-button sk-outline" disabled={!code || asking}>
            Check
          </button>
          <button type="button" className="sk-button" onClick={close}>
            Cancel
          </button>
          {said && (
            <span id={id} role="status" data-bad={!said.ok || undefined}>
              {said.text}
            </span>
          )}
        </form>
      )}
    </>
  );
}
