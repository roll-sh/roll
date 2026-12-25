import { useState } from "react";
import { Inbox, Link2, Plus } from "lucide-react";
import { useKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import type { Share as Shared, ValueRequest } from "@/lib/secrets-api";
import { usePageAddress } from "../address";
import type { PageProps } from "../page";
import { AskAdmins } from "../people";
import { Unread } from "../values";
import { idOf, pathOf, read, useApi, type Project } from "./data";
import { Empty } from "./empty";
import { Firsts } from "./line";
import { Share } from "./share";
import { useSomebody } from "./who";
import { confirmAction } from "@/components/confirm-dialog";
import { first, listed, many, when } from "./words";

type Row = { id: string; at: number; by: string; ends: number; mark: "opens" | "sends"; what: string; name?: string; note?: string; item?: string; state: string; stop: () => Promise<unknown>; stopped: string };

/** Every link that works for somebody outside, whoever made it and wherever: from a secret, from something typed, with the CLI. */
export function Links({ of, project, can }: Pick<PageProps, "project" | "can"> & { of: Project }) {
  const api = useApi(project.id);
  const base = pathOf(project.id);
  const { go } = usePageAddress();
  const who = useSomebody();
  const shares = useKnown<Shared[]>(`${base}/shares`, { every: 30_000, read: () => read(`${base}/shares`) });
  const asks = useKnown<ValueRequest[]>(`${base}/value-requests`, { every: 30_000, read: () => read(`${base}/value-requests`) });
  const [sharing, setSharing] = useState(false);
  const [busy, setBusy] = useState("");
  const nameOf = (slug: string) => of.envs.find((e) => e.slug === slug)?.name ?? slug;
  const now = Date.now();
  const rows: Row[] = [
    ...(shares.value ?? [])
      .filter((s) => s.open && s.expires_at > now)
      .map((s): Row => ({
        id: s.id,
        at: s.created_at,
        by: s.created_by,
        ends: s.expires_at,
        mark: "opens",
        what: s.from ? `opens ${nameOf(s.from.environment)}'s` : "opens something that was typed in",
        name: s.from?.key,
        note: s.note,
        item: s.from && idOf(s.from.path ?? "/", s.from.key),
        state: s.opened_at ? `Last opened ${when(s.opened_at)}, ${many(s.views_left, "time")} left` : s.views_left === 1 ? "Opens once, not opened yet" : `Opens ${s.views_left} times, not opened yet`,
        stop: () => api.revokeShare(s.id),
        stopped: "The link doesn't open any more",
      })),
    ...(asks.value ?? [])
      .filter((r) => r.open && r.expires_at > now)
      .map((r): Row => ({
        id: r.id,
        at: r.created_at,
        by: r.created_by,
        ends: r.expires_at,
        mark: "sends",
        what: `asks for ${nameOf(r.environment)}'s`,
        name: r.keys.length > 2 ? `${r.keys[0]} and ${r.keys.length - 1} more` : listed(r.keys),
        note: r.note,
        state: r.answered_at ? `Last answered ${when(r.answered_at)}, ${many(r.answers_left, "answer")} left` : "Not answered yet",
        stop: () => api.cancelValueRequest(r.id),
        stopped: "The link doesn't work any more",
      })),
  ].sort((a, b) => b.at - a.at);
  const error = shares.error ?? asks.error;
  const again = () => (void shares.again(), void asks.again());

  const end = async (r: Row) => {
    if (!(await confirmAction(`End ${r.mark === "opens" ? `the link to ${r.name ?? "what was typed in"}` : `the link that asks for ${r.name}`}? ${r.mark === "opens" ? "Whoever has it can't open it any more" : "Whoever has it can't send anything any more"}, and it can't be brought back.`, { action: "End it", danger: true }))) return;
    setBusy(r.id);
    try {
      await toDo("End a link", r.stop);
      showNotice({ text: r.stopped });
    } catch (e) {
      noticeFailed("Couldn't end it", e);
    }
    setBusy("");
    again();
  };
  // Nothing is said about links until both lists are here: "none" would be wrong.
  const read_ = shares.value && asks.value;
  return (
    <div className="sk-log sk-let sk-outside">
      <Firsts>
        {can.anywhere.contents && !sharing && (
          <button type="button" className="sk-button sk-outline" onClick={() => setSharing(true)}>
            <Plus />
            Share something
          </button>
        )}
      </Firsts>
      <p className="sk-does">Whoever has one of these can open a value, or send you one, without an account. Each ends by itself, or when you end it.</p>
      {sharing && <Share room={{ of, project }} close={() => (setSharing(false), again())} />}
      {error && !read_ && (error as { status?: number }).status === 403 && (
        <Empty says="You can't see these" more={<>Only somebody who can look at every environment does. <AskAdmins /></>} />
      )}
      {error && !read_ && (error as { status?: number }).status !== 403 && <Unread what="which links are open" error={error} again={async () => again()} />}
      {read_ && !rows.length && !sharing && (
        <Empty says="None is open right now" more="A link to a value, or one that asks for it, is here until it ends." />
      )}
      {rows.map((r) => {
        const by = who(r.by);
        return (
          <div className="sk-act sk-out" key={r.id}>
            {r.mark === "opens" ? <Link2 /> : <Inbox />}
            <p>
              <b>{first(by.name)}</b> <span>{by.you ? r.what.replace(/^opens/, "share").replace(/^asks/, "ask") : r.what.replace(/^opens/, "shares")}</span>{" "}
              {r.name && (r.item && of.secrets.some((s) => s.id === r.item) ? (
                <button type="button" className="sk-link" onClick={() => go({ place: null, item: r.item })}>
                  <code>{r.name}</code>
                </button>
              ) : (
                <code>{r.name}</code>
              ))}
              <small>{[r.note && `“${r.note}”`, r.state].filter(Boolean).join(". ")}</small>
            </p>
            <time title={new Date(r.ends).toLocaleString()}>Ends {when(r.ends)}</time>
            {can.manage || by.you ? (
              <button type="button" className="sk-button sk-outline" disabled={!!busy} onClick={() => void end(r)}>
                {busy === r.id ? "Ending…" : "End"}
              </button>
            ) : (
              <span />
            )}
          </div>
        );
      })}
    </div>
  );
}
