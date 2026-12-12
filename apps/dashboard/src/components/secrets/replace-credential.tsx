import { KeyRound } from "lucide-react";
import { useState } from "react";
import { showNotice } from "@/lib/notice";
import { errorText, field, ghost, primary, textareaField } from "./ui";

/**
 * A registration's credential replaced in place (docs/secrets.md: `PATCH` a GitHub App's private
 * key, a directory's bind password, a Snowflake admin key, an Atlas client secret). roll tries
 * the new one before it keeps it, so a refused one is said here and changes nothing. The typed
 * value is dropped once it's sent or the form closes, and never shown again.
 */
export function ReplaceCredential({
  what,
  of,
  multiline = false,
  placeholder,
  replace,
  onReplaced,
}: {
  /** "private key", "bind password"… */
  what: string;
  /** The registration's name, for the labels. */
  of: string;
  multiline?: boolean;
  placeholder?: string;
  replace: (value: string) => Promise<unknown>;
  onReplaced: () => void;
}) {
  const [open, setOpen] = useState(false);
  const [value, setValue] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const close = () => (setOpen(false), setValue(""), setError(null));

  if (!open)
    return (
      <button className={ghost} onClick={() => setOpen(true)} aria-label={`Replace ${of}'s ${what}`} title={`Replace the ${what}`}>
        <KeyRound className="size-3.5" />
      </button>
    );
  const label = `${of}'s new ${what}`;
  return (
    <form
      className="rise flex basis-full flex-col gap-2 pt-1"
      onSubmit={async (e) => {
        e.preventDefault();
        if (!value.trim() || busy) return;
        setBusy(true);
        setError(null);
        try {
          await replace(multiline ? value.trim() : value);
          close();
          showNotice({ text: `${of}'s ${what} is replaced.` });
          onReplaced();
        } catch (err) {
          setError(errorText(err));
        } finally {
          setBusy(false);
        }
      }}
    >
      {multiline ? (
        <textarea autoFocus value={value} onChange={(e) => setValue(e.target.value)} rows={4} placeholder={placeholder} spellCheck={false} autoComplete="off" aria-label={label} className={`${textareaField} resize-y font-mono text-[11px]`} />
      ) : (
        <input autoFocus type="password" value={value} onChange={(e) => setValue(e.target.value)} placeholder={placeholder} spellCheck={false} autoComplete="new-password" aria-label={label} className={`${field} font-mono text-[12px]`} />
      )}
      {error && (
        <p role="alert" className="text-[11.5px] text-danger">
          Kept the old one: {error}
        </p>
      )}
      <div className="flex gap-2">
        <button type="submit" className={primary} disabled={!value.trim() || busy}>
          {busy ? "Trying it…" : `Replace the ${what}`}
        </button>
        <button type="button" className={ghost} onClick={close}>
          Cancel
        </button>
      </div>
    </form>
  );
}
