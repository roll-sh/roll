import { useEffect, useMemo, useState } from "react";
import { away, stamp } from "@/lib/tools/cron";
import { claims, decode, EXAMPLE_SECRET, headerClaims, jwtNotes, keyKind, life, verify, type Claim, type Verdict } from "@/lib/tools/jwt";
import { words } from "@/lib/tools/words/jwt-decoder";
import { WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import { Asked, Editor, Mistakes, Read, Switch, ToolPage } from "./kit";
import "./jwt.css";

/** The token with its three parts in three colours. */
const paint = (line: string) => line.split(/(\.)/).map((t, i) => <span key={i} data-part={i % 2 ? "dot" : i / 2}>{t}</span>);

const long = (ms: number) => {
  const m = Math.round(Math.abs(ms) / 60_000);
  return away(Math.max(m, 1) * 60_000).replace("in ", "");
};

function Claims({ of, part, zone }: { of: Claim[]; part: 0 | 1; zone: string }) {
  return (
    <div className="tl-jwt-claims" data-part={part}>
      <h2>{part ? "Payload" : "Header"}</h2>
      <dl>
        {of.map((c) => (
          <div key={c.name}>
            <dt>{c.name}</dt>
            <dd>
              <b>{c.value}</b>
              <span>{c.means}{c.at !== undefined && Math.abs(c.at) < 8e15 && `. ${stamp(c.at, zone).day} ${stamp(c.at, zone).year}, ${stamp(c.at, zone).time}`}</span>
            </dd>
          </div>
        ))}
      </dl>
    </div>
  );
}

/** From made to expired, with now on it. */
function Life({ payload, now, zone }: { payload: Record<string, unknown>; now: number; zone: string }) {
  const l = life(payload, now);
  const says = { live: `It works for another ${long((l.until ?? 0) - now)}.`, expired: `It expired ${long(now - (l.until ?? 0))} ago.`, early: `It starts working in ${long((l.from ?? 0) - now)}.`, forever: "It never expires." }[l.state];
  const whole = l.from !== undefined && l.until !== undefined && l.until > l.from ? (now - l.from) / (l.until - l.from) : null;
  // A bit of room past both ends, so a token that's over shows how the pin has left the bar.
  const pin = whole === null ? null : 10 + Math.min(1.1, Math.max(-0.1, whole)) * 80;
  const show = (ms?: number) => (ms === undefined || Math.abs(ms) > 8e15 ? "" : `${stamp(ms, zone).day}, ${stamp(ms, zone).time}`);
  return (
    <div className="tl-jwt-life" data-state={l.state}>
      <p>{says}</p>
      <div aria-hidden className="tl-jwt-bar">
        <span className="tl-jwt-span">{whole !== null && <i style={{ width: `${Math.min(1, Math.max(0, whole)) * 100}%` }} />}</span>
        {pin !== null && <b style={{ left: `${pin}%` }}><i>now</i></b>}
      </div>
      <div className="tl-jwt-ends"><span>{l.from !== undefined && <>Made<b>{show(l.from)}</b></>}</span><span>{l.until !== undefined ? <>Expires<b>{show(l.until)}</b></> : "No end"}</span></div>
    </div>
  );
}

export function JwtPage({ example, now: opened }: { example: string; now: number }) {
  const [text, setText] = useState(example);
  const [key, setKey] = useState(EXAMPLE_SECRET);
  const [base64, setBase64] = useState(false);
  const [now, setNow] = useState(opened);
  const [zone, setZone] = useState("UTC");
  const [verdict, setVerdict] = useState<Verdict | null>(null);
  useEffect(() => {
    setZone(Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC");
    setNow(Date.now());
    const tick = setInterval(() => setNow(Date.now()), 10_000);
    return () => clearInterval(tick);
  }, []);

  const read = useMemo(() => decode(text), [text]);
  const token = "payload" in read ? read : null;
  const kind = token && keyKind(token.header.alg);
  useEffect(() => {
    let stale = false;
    if (!token || !key.trim()) setVerdict(null);
    else void verify(token, key, base64).then((v) => stale || setVerdict(v));
    return () => {
      stale = true;
    };
  }, [token, key, base64]);
  const notes = token ? jwtNotes(token) : [];
  const ok = verdict && "ok" in verdict ? verdict.ok : null;

  return (
    <ToolPage slug="jwt-decoder" words={words} hue="var(--viz-2)">
      <div className={`${WRAP} tl-jwt`}>
        <div className="min-w-0">
          <Editor wrap label="A JSON Web Token" value={text} set={(t) => {
            setText(t);
            // The example's secret is no use for anybody else's token.
            if (key === EXAMPLE_SECRET) setKey("");
          }} paint={paint} least={6} hint="eyJhbGciOi…" className="tl-jwt-token" />
          <div className="mt-2 flex flex-wrap justify-between gap-2 text-[13px] text-muted">
            <p role="status" className={token ? "" : "text-danger"}>{token ? "Three parts. Only the last one proves anything." : "error" in read && read.error}</p>
            <button type="button" onClick={() => { setText(""); setKey(""); }} className={`rounded hover:text-fg ${FOCUS}`}>Clear</button>
          </div>

          <div className="tl-jwt-key" data-ok={ok ?? undefined}>
            <label htmlFor="jwt-key" className="text-[14px] font-medium">{kind === "public" ? "Its public key, as a PEM, a JWK or a JWKS" : "The secret it was signed with"}</label>
            <textarea id="jwt-key" value={key} onChange={(e) => setKey(e.target.value)} rows={kind === "public" ? 6 : 2} spellCheck={false} autoCapitalize="off" autoCorrect="off" autoComplete="off" placeholder={kind === "public" ? "-----BEGIN PUBLIC KEY-----" : "Paste it to check the signature"} />
            <div className="flex flex-wrap items-center justify-between gap-3">
              <p aria-live="polite" className="text-[14px]">
                {!token || !verdict ? <span className="text-muted">{key.trim() ? "Checking…" : "Not checked yet. Until then, don’t trust what it says."}</span> : "error" in verdict ? <span className="text-danger">{verdict.error}</span> : verdict.ok ? <b className="font-medium text-ok">The signature is right.</b> : <b className="font-medium text-danger">The signature is wrong. Another key made it, or the token was changed.</b>}
                {verdict && "ok" in verdict && verdict.note && <span className="block text-[13px] text-muted">{verdict.note}</span>}
              </p>
              {kind !== "public" && <Switch on={base64} set={setBase64}>The secret is base64</Switch>}
            </div>
          </div>
        </div>

        <div className="min-w-0">
          {token ? (
            <>
              <Life payload={token.payload} now={now} zone={zone} />
              {notes.length > 0 && <ul className="mt-5 space-y-2 text-[14px] leading-relaxed text-muted">{notes.map((n) => <li key={n} className="tl-note-bad">{n}</li>)}</ul>}
              <Claims of={headerClaims(token.header)} part={0} zone={zone} />
              <Claims of={claims(token.payload)} part={1} zone={zone} />
            </>
          ) : <p className="tl-jwt-none">What’s in the token shows here.</p>}
        </div>
      </div>

      <div className="border-t border-line">
        <Mistakes words={words} look="side" />
        <Read words={words} look="left" />
        <Asked words={words} look="beside" />
      </div>
    </ToolPage>
  );
}
