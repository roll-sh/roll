import { ShieldCheck } from "lucide-react";
import { useState } from "react";
import { errorText, field, ghost } from "./ui";

/**
 * Check a code from an authenticator app against a TOTP key's seed (`POST …/totp/verify`), as a
 * service does without holding the seed: right after setting one up, to see the app matches. It
 * answers only yes or no (the step either side counts too). It takes `write`, not `reveal`: every
 * check is a guess, so only whoever could set the seed may ask.
 */
export function TotpCheck({ name, check }: { name: string; check: (code: string) => Promise<{ valid: boolean }> }) {
  const [open, setOpen] = useState(false);
  const [code, setCode] = useState("");
  const [said, setSaid] = useState<{ ok: boolean; text: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const ok = /^\d{6,8}$/.test(code);
  if (!open)
    return (
      <button type="button" className={ghost} onClick={() => setOpen(true)} aria-label={`Check a code against ${name}`} title="Check a code from your authenticator app against this seed">
        <ShieldCheck className="size-3.5" />
      </button>
    );
  return (
    <form
      className="flex items-center gap-1.5"
      onSubmit={async (e) => {
        e.preventDefault();
        if (!ok || busy) return;
        setBusy(true);
        try {
          const r = await check(code);
          setSaid(r.valid ? { ok: true, text: "It matches" } : { ok: false, text: "It doesn't match" });
        } catch (err) {
          setSaid({ ok: false, text: errorText(err) });
        } finally {
          setBusy(false);
          setCode("");
        }
      }}
      onKeyDown={(e) => e.key === "Escape" && (setOpen(false), setSaid(null))}
    >
      <input
        autoFocus
        value={code}
        onChange={(e) => (setCode(e.target.value.replace(/\D/g, "").slice(0, 8)), setSaid(null))}
        inputMode="numeric"
        autoComplete="one-time-code"
        placeholder="123456"
        aria-label={`A code for ${name}`}
        className={`${field} h-7 w-24 font-mono text-[12px]`}
      />
      {said && (
        <span role="status" className={`text-[11.5px] ${said.ok ? "text-ok" : "text-danger"}`}>
          {said.text}
        </span>
      )}
      <button type="submit" className={ghost} disabled={!ok || busy} title="Five wrong codes in 15 minutes lock checks on this key for the rest of the window, a service's too">
        {busy ? "Checking…" : "Check"}
      </button>
    </form>
  );
}
