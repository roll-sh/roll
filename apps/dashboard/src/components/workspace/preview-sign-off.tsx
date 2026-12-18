import { Check } from "lucide-react";
import { useState } from "react";
import { useSession } from "@/lib/accounts-session";
import { previewsApi, type Preview, type PreviewSignOff } from "@/lib/previews-api";
import { errorText } from "./previews-common";

/** What a sign-off waits on, in a line. */
function said(s: PreviewSignOff): string {
  const held = s.required ? " It can't land meanwhile." : "";
  switch (s.state) {
    case "signed":
      return "Everyone asked signed off at this push.";
    case "pending":
      return `They're asked once the preview is up at this push.${held}`;
    case "nobody":
      return `Nobody named can sign off on this one: name someone other than its author.${held}`;
    default:
      return `Waiting for ${s.people.filter((x) => !x.at && !x.not_asked).length} of ${s.people.filter((x) => !x.not_asked).length} to sign off at this push.${held}`;
  }
}

/**
 * A change's preview's sign-off (docs/previews.md, "A sign-off from the people you name"): the
 * people the project names (and the change added), who has signed off at this push, and "Sign
 * off" for the signed-in person when they're one of those still asked. It's theirs alone to
 * give: roll refuses anyone who isn't asked, the change's author and every token. Nothing where
 * the project asks for no sign-off.
 */
export function SignOff({ p, onChange }: { p: Preview; onChange: (p: Preview) => void }) {
  const session = useSession();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const s = p.sign_off;
  if (!s || !p.change) return null;
  const me = session.status === "signed_in" ? session.user.handle.toLowerCase() : null;
  const mine = s.state === "waiting" && s.people.some((x) => x.name === me && !x.at && !x.not_asked);
  const sign = async () => {
    setBusy(true);
    setError(null);
    try {
      onChange(await previewsApi.signOff(p.id, s.head));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="mb-3 text-[11.5px]" data-section="sign-off">
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-medium text-fg">Sign-off</span>
        <span className="text-muted">{said(s)}</span>
        {mine && (
          <button type="button" disabled={busy || p.desired === "deleted"} onClick={() => void sign()} className="h-6 rounded-md border border-line-2 px-2 text-fg hover:bg-fg/[0.05] disabled:opacity-50">
            {busy ? "Signing off…" : "Sign off"}
          </button>
        )}
      </div>
      <ul className="mt-1 flex flex-wrap gap-x-3 gap-y-0.5" aria-label="Who signs off">
        {s.people.map((x) => (
          <li key={x.name} className={`flex items-center gap-1 ${x.at ? "text-soft" : "text-subtle"}`}>
            {x.at ? <Check className="size-3.5 shrink-0" strokeWidth={1.5} aria-hidden /> : null}
            <span>@{x.name}</span>
            <span>{x.at ? "signed off" : x.not_asked === "author" ? "its author, not asked" : x.not_asked === "gone" ? "can't open its previews, not asked" : s.state === "pending" ? "to be asked" : "asked"}</span>
          </li>
        ))}
      </ul>
      {error && <p className="mt-1 text-danger">{error}</p>}
    </div>
  );
}
