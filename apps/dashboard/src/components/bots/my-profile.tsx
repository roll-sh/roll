import { useEffect, useRef, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { Switch } from "@/components/ui";
import { viewerBots, type Profile, type ProfileEntry } from "@/lib/bots-api";
import { onProfile } from "@/lib/bots-events";
import { useBotStream, usePollWhenDown } from "@/lib/bots-live";
import { ago, agoMs } from "@/lib/time";
import { errorText } from "@/lib/error-text";
import { Failed, Rows, useLoad, useWho } from "./app-ui";

/** `/dashboard/settings/profile`: the person's own, signed in; nobody else's page shows it. */
export function ProfilePage() {
  const who = useWho();
  return (
    <div className="mx-auto max-w-3xl space-y-8">
      <div>
        <h1 className="text-2xl font-semibold tracking-[-0.04em]">Your profile</h1>
        <p className="text-[13px] text-muted">What your bots keep for you. Only you see this page.</p>
      </div>
      {who.status === "in" && who.handle ? <BotsKeep handle={who.handle} /> : who.status === "loading" ? <Rows n={3} /> : <p className="text-[13px] text-muted">Sign in to see what your bots keep for you.</p>}
    </div>
  );
}

/**
 * What a person's bots keep for them (docs/code/bots.md §7.9), on their own profile page and
 * nowhere else: what their own bots learned about their setup, the preferences every turn of theirs
 * reads, the notes a bot reads only when asked in their own chat, and the names of the secrets they
 * keep. Facts and entries are edited in place. Each is forgotten from its row (a
 * secret after a confirm); whether other people's bots read the preferences is one switch. Live on
 * their own stream (`profile`); read again when the stream comes back, and slowly while it's down.
 */
export function BotsKeep({ handle }: { handle: string }) {
  const p = useLoad(() => viewerBots.profile(), [handle]);
  // Each profile event: the secrets' names may have changed too (a card saved one).
  const [rev, setRev] = useState(0);
  // Their own stream carries the whole profile after any change (theirs, a bot's, an undo).
  const live = useBotStream([handle], () => {});
  useEffect(
    () =>
      onProfile((next, owner) => {
        // Only the person's own stream speaks for their profile.
        if (owner.toLowerCase() !== handle.toLowerCase()) return;
        p.set(next);
        setRev((n) => n + 1);
      }),
    [p.set, handle],
  );
  // What changed while the stream was down: read again when it's back.
  const was = useRef(live);
  useEffect(() => {
    if (live && !was.current) {
      void p.reload();
      setRev((n) => n + 1);
    }
    was.current = live;
  }, [live, p.reload]);
  usePollWhenDown(live, () => void p.reload());
  return (
    <section id="bots" className="rise scroll-mt-16">
      <h2 className="text-[15px] font-semibold tracking-[-0.03em]">What your bots keep for you</h2>
      <p className="mt-0.5 text-[12.5px] text-muted">Yours wherever you work: no org sees it. Your own bots learn your setup as they go; any bot saves what you ask it to remember.</p>
      <div className="mt-3">
      {p.status === "loading" ? (
        <Rows n={2} />
      ) : p.status === "error" ? (
        <Failed what="what your bots keep" error={p.error} onRetry={() => void p.reload()} />
      ) : p.status === "absent" || !p.data ? (
        <p className="text-[12.5px] text-subtle">Bots aren&apos;t on this roll.</p>
      ) : (
        <Kept profile={p.data} rev={rev} onChanged={(next) => p.set(next)} />
      )}
      </div>
    </section>
  );
}

function Kept({ profile: p, rev, onChanged }: { profile: Profile; rev: number; onChanged: (p: Profile) => void }) {
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  // Every list an entry may be in, with `f` applied.
  const each = (f: (l: ProfileEntry[]) => ProfileEntry[]): Profile => ({ ...p, preferences: f(p.preferences), notes: f(p.notes), facts: f(p.facts ?? []) });
  const keep = async (e: ProfileEntry) => {
    setBusy(e.id);
    setError(null);
    try {
      const kept = await viewerBots.confirmProfileEntry(e.id);
      onChanged(each((l) => l.map((x) => (x.id === e.id ? kept : x))));
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(null);
    }
  };
  const forget = async (e: ProfileEntry) => {
    setBusy(e.id);
    setError(null);
    const was = p;
    onChanged(each((l) => l.filter((x) => x.id !== e.id)));
    try {
      await viewerBots.forgetProfileEntry(e.id);
    } catch (err) {
      onChanged(was);
      setError(errorText(err));
    } finally {
      setBusy(null);
    }
  };
  const rewrite = async (e: ProfileEntry, text: string) => {
    setBusy(e.id);
    setError(null);
    try {
      const saved = await viewerBots.editProfileEntry(e.id, text);
      onChanged(each((l) => l.map((x) => (x.id === e.id ? saved : x))));
      return true;
    } catch (err) {
      setError(errorText(err));
      return false;
    } finally {
      setBusy(null);
    }
  };
  const forgetAll = async () => {
    if (busy || !(await confirmAction("Forget everything your bots learned about your setup? They'll ask you again.", { action: "Forget everything", danger: true, keep: "Keep it" }))) return;
    setBusy("facts");
    setError(null);
    try {
      await viewerBots.forgetProfileFacts();
      onChanged({ ...p, facts: [] });
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(null);
    }
  };
  const [sharing, setSharing] = useState(false);
  const share = async (on: boolean) => {
    if (sharing) return;
    setSharing(true);
    setError(null);
    try {
      onChanged(await viewerBots.setProfileSettings({ other_bots: on }));
    } catch (err) {
      setError(errorText(err));
    } finally {
      setSharing(false);
    }
  };
  return (
    <div className="space-y-5">
      <Entries
        title="What they know about your setup"
        hint="Your own bots learn these as they work and read them in every turn for you, in your space and your orgs. Starting a chat fresh keeps them."
        empty="Nothing yet. Your own bots note your repos, services and stack as they learn them."
        list={p.facts ?? []}
        busy={busy}
        onForget={forget}
        onKeep={keep}
        onEdit={rewrite}
        action={
          p.facts?.length ? (
            <button type="button" disabled={busy !== null} onClick={() => void forgetAll()} className="ml-auto shrink-0 rounded px-1 text-[12px] text-muted transition-colors hover:text-danger disabled:opacity-50">
              {busy === "facts" ? "Forgetting…" : "Forget everything"}
            </button>
          ) : null
        }
      />
      <Entries title="Preferences" hint="Every bot working for you reads these." empty="None yet. Tell a bot “remember I prefer pnpm”." list={p.preferences} busy={busy} onForget={forget} onKeep={keep} onEdit={rewrite} />
      <Entries title="Notes" hint="A bot reads these only when you ask, in your own chat with it." empty="None yet." list={p.notes} busy={busy} onForget={forget} onKeep={keep} onEdit={rewrite} />
      {p.secrets && <Secrets at={p.secrets} rev={rev} />}
      <Connections />
      <div className="flex items-center gap-4">
        <div className="min-w-0 flex-1">
          <p className="text-[13px]">Your org&apos;s bots read your preferences</p>
          <p className="text-[12px] text-subtle">{p.other_bots ? "When you ask them, in your own turns. Off: only your own bots do." : "Off: only your own bots read them."}</p>
        </div>
        <Switch checked={p.other_bots} disabled={sharing} onChange={(on) => void share(on)} aria-label="Your org's bots read your preferences" />
      </div>
      {error && (
        <p role="alert" className="text-[12px] text-danger">
          {error}
        </p>
      )}
    </div>
  );
}

function Entries({
  title,
  hint,
  empty,
  list,
  busy,
  onForget,
  onKeep,
  onEdit,
  action,
}: {
  title: string;
  hint: string;
  empty: string;
  list: ProfileEntry[];
  busy: string | null;
  onForget: (e: ProfileEntry) => void;
  onKeep: (e: ProfileEntry) => void;
  onEdit: (e: ProfileEntry, text: string) => Promise<boolean>;
  action?: React.ReactNode;
}) {
  const now = Math.floor(Date.now() / 1000);
  const [editing, setEditing] = useState<{ id: string; text: string } | null>(null);
  const save = async (e: ProfileEntry) => {
    const text = editing?.text.trim();
    if (!text || text === e.text) return setEditing(null);
    if (await onEdit(e, text)) setEditing(null);
  };
  return (
    <div>
      <div className="mb-2 flex items-baseline gap-2 text-[12.5px]">
        <span className="shrink-0 font-medium">{title}</span>
        <span className="min-w-0 text-[12px] text-subtle">{hint}</span>
        {action}
      </div>
      {list.length ? (
        <ul className="divide-y divide-line rounded-lg border border-line" aria-label={title}>
          {list.map((e) => (
            <li key={e.id} className="bot-arrive flex items-start gap-3 px-3 py-2">
              {editing?.id === e.id ? (
                <form
                  className="flex min-w-0 flex-1 items-start gap-2"
                  onSubmit={(ev) => {
                    ev.preventDefault();
                    void save(e);
                  }}
                >
                  <textarea
                    autoFocus
                    aria-label={`Edit: ${e.text}`}
                    value={editing.text}
                    rows={e.kind === "fact" ? 1 : 3}
                    maxLength={e.kind === "fact" ? 280 : 2048}
                    onChange={(ev) => setEditing({ id: e.id, text: ev.target.value })}
                    onKeyDown={(ev) => {
                      if (ev.key === "Escape") setEditing(null);
                      if (ev.key === "Enter" && !ev.shiftKey) {
                        ev.preventDefault();
                        void save(e);
                      }
                    }}
                    className="min-w-0 flex-1 resize-none rounded-md border border-line bg-bg px-2 py-1 text-[13px] leading-snug outline-none focus:border-line-2"
                  />
                  <button type="submit" disabled={busy === e.id} className="shrink-0 rounded px-1 py-1 text-[12px] text-fg/85 transition-colors hover:text-fg disabled:opacity-50">
                    Save
                  </button>
                  <button type="button" onClick={() => setEditing(null)} className="shrink-0 rounded px-1 py-1 text-[12px] text-muted transition-colors hover:text-fg">
                    Cancel
                  </button>
                </form>
              ) : (
                <div className="min-w-0 flex-1">
                  <p className="text-[13px] leading-snug whitespace-pre-wrap wrap-anywhere">{e.text}</p>
                  <p className="mt-0.5 text-[11.5px] text-subtle">
                    {e.pending ? "Waiting for you · " : ""}
                    {e.source.kind === "bot" ? (e.source.bot ? `${e.kind === "fact" ? "Learned" : "Saved"} by @${e.source.bot.split("/").pop()}` : `${e.kind === "fact" ? "Learned" : "Saved"} by a bot`) : "You wrote it"} · {ago(e.updated_at, now)}
                  </p>
                </div>
              )}
              {editing?.id !== e.id && (
                <button type="button" disabled={busy === e.id} onClick={() => setEditing({ id: e.id, text: e.text })} className="shrink-0 rounded px-1 text-[12px] text-muted transition-colors hover:text-fg disabled:opacity-50">
                  Edit
                </button>
              )}
              {e.pending && (
                <button type="button" disabled={busy === e.id} onClick={() => onKeep(e)} className="shrink-0 rounded px-1 text-[12px] text-fg/85 transition-colors hover:text-fg disabled:opacity-50">
                  Keep
                </button>
              )}
              <button type="button" disabled={busy === e.id} onClick={() => onForget(e)} className="shrink-0 rounded px-1 text-[12px] text-muted transition-colors hover:text-fg disabled:opacity-50">
                Forget
              </button>
            </li>
          ))}
        </ul>
      ) : (
        <p className="text-[12.5px] text-subtle">{empty}</p>
      )}
    </div>
  );
}

/** The secrets kept in their own `profile` project: names only, each with Forget. */
function Secrets({ at, rev }: { at: { project: string; environment: string }; rev: number }) {
  const names = useLoad(async () => (await import("@/lib/profile-secret")).profileSecretNames(at), [at.project, at.environment]);
  // A profile event (a card saved one): read the names again, keeping what's shown meanwhile.
  const first = useRef(true);
  useEffect(() => {
    if (first.current) {
      first.current = false;
      return;
    }
    void names.reload();
  }, [rev, names.reload]);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const forget = async (name: string) => {
    if (busy || !(await confirmAction(`Forget ${name}? Its value is deleted from your own secrets.`, { action: "Forget", danger: true, keep: "Keep it" }))) return;
    setBusy(name);
    setError(null);
    try {
      await (await import("@/lib/profile-secret")).forgetProfileSecret(at, name);
      names.set((names.data ?? []).filter((n) => n !== name));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(null);
    }
  };
  return (
    <div>
      <p className="mb-2 flex items-baseline gap-2 text-[12.5px]">
        <span className="font-medium">Secrets</span>
        <span className="text-[12px] text-subtle">In your own roll secrets. Only the names show here.</span>
      </p>
      {names.status === "loading" ? (
        <Rows n={1} />
      ) : names.data?.length ? (
        <ul className="divide-y divide-line rounded-lg border border-line" aria-label="Secrets">
          {names.data.map((n) => (
            <li key={n} className="flex items-center gap-3 px-3 py-2">
              <span className="min-w-0 flex-1 truncate font-mono text-[12.5px]">{n}</span>
              <button type="button" disabled={busy !== null} onClick={() => void forget(n)} className="shrink-0 rounded px-1 text-[12px] text-muted transition-colors hover:text-fg disabled:opacity-50">
                {busy === n ? "Forgetting…" : "Forget"}
              </button>
            </li>
          ))}
        </ul>
      ) : (
        <p className="text-[12.5px] text-subtle">None yet.</p>
      )}
      {(error ?? names.error) && (
        <p role="alert" className="mt-1.5 text-[12px] text-danger">
          {error ?? names.error}
        </p>
      )}
    </div>
  );
}

/**
 * Their own connections (docs/mcp.md, "A person's own connections"): Linear, Notion and the rest,
 * which their own bots use as them and nobody else does. Disconnecting one of their own removes it.
 */
function Connections() {
  const list = useLoad(async () => (await import("@/lib/my-connections")).myConnectionsApi.list(), []);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const disconnect = async (upstream: string, name: string) => {
    if (busy || !(await confirmAction(`Disconnect ${name}? Your bots stop using it from their next turn.`, { action: "Disconnect", danger: true, keep: "Keep it" }))) return;
    setBusy(upstream);
    setError(null);
    try {
      await (await import("@/lib/my-connections")).myConnectionsApi.disconnect(upstream);
      list.set((list.data ?? []).filter((c) => c.upstream !== upstream));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(null);
    }
  };
  if (list.status === "absent") return null;
  return (
    <div>
      <p className="mb-2 flex items-baseline gap-2 text-[12.5px]">
        <span className="font-medium">Your connections</span>
        <span className="text-[12px] text-subtle">Your own bots use these as you. No org, admin or other member does.</span>
      </p>
      {list.status === "loading" ? (
        <Rows n={1} />
      ) : list.data?.length ? (
        <ul className="divide-y divide-line rounded-lg border border-line" aria-label="Your connections">
          {list.data.map((c) => (
            <li key={c.upstream} className="flex items-center gap-3 px-3 py-2">
              <span className="min-w-0 flex-1 truncate text-[13px]">
                <span className="font-mono text-[12.5px]">{c.name}</span>
                <span className="ml-2 text-[12px] text-subtle">
                  {c.connection?.state === "connected" ? `${c.tools} ${c.tools === 1 ? "tool" : "tools"} · connected ${agoMs(c.connection.connected_at)}` : c.connection ? "Sign in again: it stopped working" : "Not signed in"}
                </span>
              </span>
              <button type="button" disabled={busy !== null} onClick={() => void disconnect(c.upstream, c.name)} className="shrink-0 rounded px-1 text-[12px] text-muted transition-colors hover:text-fg disabled:opacity-50">
                {busy === c.upstream ? "Disconnecting…" : "Disconnect"}
              </button>
            </li>
          ))}
        </ul>
      ) : (
        <p className="text-[12.5px] text-subtle">None yet. Ask your own bot “connect my Linear”.</p>
      )}
      {(error ?? list.error) && (
        <p role="alert" className="mt-1.5 text-[12px] text-danger">
          {error ?? list.error}
        </p>
      )}
    </div>
  );
}
