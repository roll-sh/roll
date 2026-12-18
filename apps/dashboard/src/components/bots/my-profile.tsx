import { useEffect, useState } from "react";
import { Switch } from "@/components/ui";
import { viewerBots, type Profile, type ProfileEntry } from "@/lib/bots-api";
import { onProfile } from "@/lib/bots-events";
import { useBotStream } from "@/lib/bots-live";
import { ago } from "@/lib/time";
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
 * What a person's bots keep for them (docs/code/bots.md §7.9), on their own account page and
 * nowhere else: the preferences every turn of theirs reads, the notes a bot reads only when asked
 * in their own chat, and where the secrets went. Each is forgotten with one press; whether other
 * people's bots read the preferences is one switch. Live on their own stream (`profile`).
 */
export function BotsKeep({ handle }: { handle: string }) {
  const p = useLoad(() => viewerBots.profile(), [handle]);
  // Their own stream carries the whole profile after any change (theirs, a bot's, an undo).
  useBotStream([handle], () => {});
  useEffect(() => onProfile((next) => p.set(next)), [p.set]);
  return (
    <section id="bots" className="rise scroll-mt-16">
      <h2 className="text-[15px] font-semibold tracking-[-0.03em]">What your bots keep for you</h2>
      <p className="mt-0.5 text-[12.5px] text-muted">Yours wherever you work: no org sees it. Bots save these when you ask them to remember something about you.</p>
      <div className="mt-3">
      {p.status === "loading" ? (
        <Rows n={2} />
      ) : p.status === "error" ? (
        <Failed what="what your bots keep" error={p.error} onRetry={() => void p.reload()} />
      ) : p.status === "absent" || !p.data ? (
        <p className="text-[12.5px] text-subtle">Bots aren&apos;t on this roll.</p>
      ) : (
        <Kept profile={p.data} onChanged={(next) => p.set(next)} />
      )}
      </div>
    </section>
  );
}

function Kept({ profile: p, onChanged }: { profile: Profile; onChanged: (p: Profile) => void }) {
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const keep = async (e: ProfileEntry) => {
    setBusy(e.id);
    setError(null);
    try {
      const kept = await viewerBots.confirmProfileEntry(e.id);
      const put = (l: ProfileEntry[]) => l.map((x) => (x.id === e.id ? kept : x));
      onChanged({ ...p, preferences: put(p.preferences), notes: put(p.notes) });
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
    onChanged({ ...p, preferences: p.preferences.filter((x) => x.id !== e.id), notes: p.notes.filter((x) => x.id !== e.id) });
    try {
      await viewerBots.forgetProfileEntry(e.id);
    } catch (err) {
      onChanged(was);
      setError(errorText(err));
    } finally {
      setBusy(null);
    }
  };
  const share = async (on: boolean) => {
    setError(null);
    try {
      onChanged(await viewerBots.setProfileSettings({ other_bots: on }));
    } catch (err) {
      setError(errorText(err));
    }
  };
  return (
    <div className="space-y-5">
      <Entries title="Preferences" hint="Every bot working for you reads these." empty="None yet. Tell a bot “remember I prefer pnpm”." list={p.preferences} busy={busy} onForget={forget} onKeep={keep} />
      <Entries title="Notes" hint="A bot reads these only when you ask, in your own chat with it." empty="None yet." list={p.notes} busy={busy} onForget={forget} onKeep={keep} />
      {p.secrets && <Secrets at={p.secrets} />}
      <div className="flex items-center gap-4">
        <div className="min-w-0 flex-1">
          <p className="text-[13px]">Your org&apos;s bots read your preferences</p>
          <p className="text-[12px] text-subtle">{p.other_bots ? "When you ask them, in your own turns. Off: only your own bots do." : "Off: only your own bots read them."}</p>
        </div>
        <Switch checked={p.other_bots} onChange={(on) => void share(on)} aria-label="Your org's bots read your preferences" />
      </div>
      {error && (
        <p role="alert" className="text-[12px] text-danger">
          {error}
        </p>
      )}
    </div>
  );
}

function Entries({ title, hint, empty, list, busy, onForget, onKeep }: { title: string; hint: string; empty: string; list: ProfileEntry[]; busy: string | null; onForget: (e: ProfileEntry) => void; onKeep: (e: ProfileEntry) => void }) {
  const now = Math.floor(Date.now() / 1000);
  return (
    <div>
      <p className="mb-2 flex items-baseline gap-2 text-[12.5px]">
        <span className="font-medium">{title}</span>
        <span className="text-[12px] text-subtle">{hint}</span>
      </p>
      {list.length ? (
        <ul className="divide-y divide-line rounded-lg border border-line" aria-label={title}>
          {list.map((e) => (
            <li key={e.id} className="bot-arrive flex items-start gap-3 px-3 py-2">
              <div className="min-w-0 flex-1">
                <p className="text-[13px] leading-snug whitespace-pre-wrap wrap-anywhere">{e.text}</p>
                <p className="mt-0.5 text-[11.5px] text-subtle">
                  {e.pending ? "Waiting for you · " : ""}
                  {e.source.kind === "bot" ? (e.source.bot ? `Saved by @${e.source.bot.split("/").pop()}` : "Saved by a bot") : "You wrote it"} · {ago(e.updated_at, now)}
                </p>
              </div>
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
function Secrets({ at }: { at: { project: string; environment: string } }) {
  const names = useLoad(async () => (await import("@/lib/profile-secret")).profileSecretNames(at), [at.project, at.environment]);
  const [error, setError] = useState<string | null>(null);
  const forget = async (name: string) => {
    setError(null);
    try {
      await (await import("@/lib/profile-secret")).forgetProfileSecret(at, name);
      names.set((names.data ?? []).filter((n) => n !== name));
    } catch (e) {
      setError(errorText(e));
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
              <button type="button" onClick={() => void forget(n)} className="shrink-0 rounded px-1 text-[12px] text-muted transition-colors hover:text-fg">
                Forget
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
