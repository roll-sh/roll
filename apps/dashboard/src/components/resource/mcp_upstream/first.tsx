import { useState } from "react";
import { LogIn } from "lucide-react";
import { Switch } from "@/components/agents/ui/switch";
import { rowKey, type ReviewRow } from "@/lib/mcp-gateway-api";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { Button, Failed, Say, Wait } from "../states";
import type { useActions } from "./actions";
import { useOpenServer } from "./data";
import { Name, SaidAtList } from "./overview";
import { groups, saysOf, unusable, whyOf } from "./words";

/** Just added: its admin signs in, then says what agents may do. Nothing is on before that. */
export function First({ review }: { review: ReturnType<typeof useActions>["review"] }) {
  const { up, detail, rows, manages, signIn, wrong, busy } = useOpenServer();
  const { card } = useOpenCard();
  // Nothing until somebody turns it on: that something only reads is what the server says of itself.
  // Each with the hash it was read with: one that changed since is off again, until somebody turns that on.
  const [chosen, choose] = useState<Readonly<Record<string, string>>>({});
  const { name } = card;
  if (!manages)
    return (
      <Say title="Not set up yet">
        An admin first says what agents may do at {name}. <AskAdmins />
      </Say>
    );
  if (up.auth === "oauth" && (!up.connection || up.connection.state === "reconnect"))
    return (
      <Say
        title={up.connection === undefined ? "Sign in to roll as yourself" : `Sign in at ${name}`}
        action={
          up.connection !== undefined && (
            <Button data-main="" disabled={signIn.busy} onClick={signIn.run}>
              <LogIn />
              {signIn.busy ? "Opening…" : "Sign in"}
            </Button>
          )
        }
      >
        {up.connection === undefined ? `${name} shows its tools to a person, and you're here with roll's own key.` : "Your agents see what you can see there. Everybody else signs in for themselves. After that you say what agents may do."}
      </Say>
    );
  if (!detail.value) return detail.error ? <Failed what="its tools" error={detail.error} again={detail.again} /> : <Wait />;
  if (!detail.value.reachable)
    return (
      <Say title={`${name} doesn't answer`} action={<Button onClick={() => void detail.again()}>Try again</Button>}>
        {whyOf(detail.value.error ?? "It gave no reason")} <SaidAtList error={detail.value.error} />
      </Say>
    );

  const usable = rows.filter((r) => r.state === "new" && !unusable(r));
  if (!usable.length) return <Say title={`${name} has no tools yet`} action={<Button onClick={() => void detail.again()}>Look again</Button>} />;
  // What roll found something in is read first, so it's never on by itself.
  const suspect = (r: ReviewRow) => !!r.findings?.length;
  const on = (r: ReviewRow) => !suspect(r) && !!r.hash && chosen[rowKey(r)] === r.hash;
  const moved = (r: ReviewRow) => !!chosen[rowKey(r)] && chosen[rowKey(r)] !== r.hash;
  const flip = (all: readonly ReviewRow[], to: boolean) => choose((was) => ({ ...was, ...Object.fromEntries(all.filter((r) => !suspect(r)).map((r) => [rowKey(r), (to && r.hash) || ""])) }));
  const picked = usable.filter(on);
  const parts: (readonly [string, readonly ReviewRow[]])[] = [
    ...groups.map(([action, title]) => [title, usable.filter((r) => r.kind === "tool" && r.action === action)] as const),
    ["Prompts", usable.filter((r) => r.kind === "prompt")],
    ["Resources", usable.filter((r) => r.kind === "resource")],
  ];
  return (
    <div className="mu mu-first">
      <div className="mu-top">
        <div>
          <h2>What may agents do at {name}?</h2>
          <p className="mu-quiet">Nothing is on yet, and what&apos;s off, agents don&apos;t even see. What only reads is what {name} says about itself.</p>
        </div>
        <Button data-main="" disabled={busy === "first" || !picked.length} onClick={() => void review("first", picked)}>
          {busy === "first" ? "One moment…" : picked.length ? `Allow ${picked.length === usable.length ? "all" : picked.length}` : "Allow"}
        </Button>
      </div>
      {wrong.first && (
        <p data-bad="" role="alert">
          {wrong.first}
        </p>
      )}
      {parts.map(([title, its]) => {
        const some = its.filter((r) => !suspect(r));
        return (
          its.length > 0 && (
            <section key={title} className="mu-group">
              <h3>
                {title}
                {some.length > 1 && (
                  <button className="rp-place" onClick={() => flip(some, !some.every(on))}>
                    {some.every(on) ? "Turn all off" : "Turn all on"}
                  </button>
                )}
              </h3>
              <ul className="mu-list">
                {its.map((r) => (
                  <li key={rowKey(r)} data-off={!on(r) || undefined}>
                    <Name row={r}>
                      <strong>{r.name}</strong>
                      {moved(r) && <em>{name} changed it after you turned it on, so it&apos;s off again.</em>}
                      <span>{saysOf(r)}</span>
                    </Name>
                    {suspect(r) ? <span className="mu-quiet">Look at it after this</span> : <Switch size="sm" className="mu-switch" checked={on(r)} aria-label={`Agents may use ${r.name}`} onCheckedChange={(v) => flip([r], v)} />}
                  </li>
                ))}
              </ul>
            </section>
          )
        );
      })}
    </div>
  );
}
