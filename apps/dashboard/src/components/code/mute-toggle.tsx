import { useEffect, useState } from "react";
import { codeApi } from "@/lib/code-api";
import { noticeFailed } from "@/lib/notice";

type Level = "participating" | "all" | "mentions";

/** The three ways a person hears of a pull request or issue, and what each one means. */
const LEVELS: readonly (readonly [Level, string, string])[] = [
  ["participating", "Participating", "Mentions, replies where you took part, and what happens to it reach your inbox."],
  ["all", "All activity", "Every comment here, and a pull request's landing or closing, reaches your inbox."],
  ["mentions", "Mentions only", "Only a mention of you reaches your inbox from here."],
];

/**
 * A pull request's or issue's notifications for the signed-in person (GitHub's sidebar
 * Notifications): participating (the default), subscribed to all of it, or muted to mentions
 * only. Nothing shows until the server says which it is.
 */
export function MuteToggle({ kind, id }: { kind: "change" | "work"; id: string }) {
  const [level, setLevel] = useState<Level | null>(null);
  useEffect(() => {
    let live = true;
    codeApi.muted(kind, id).then(
      (m) => live && setLevel(m.muted ? "mentions" : m.subscribed ? "all" : "participating"),
      () => {},
    );
    return () => {
      live = false;
    };
  }, [kind, id]);
  if (level === null) return null;
  const choose = async (to: Level) => {
    if (to === level) return;
    const was = level;
    setLevel(to);
    try {
      // Subscribing unmutes and muting unsubscribes on the server; back to participating undoes either.
      if (to === "all") await codeApi.setSubscribed(kind, id, true);
      else if (to === "mentions") await codeApi.setMuted(kind, id, true);
      else if (was === "all") await codeApi.setSubscribed(kind, id, false);
      else await codeApi.setMuted(kind, id, false);
    } catch (e) {
      setLevel(was);
      noticeFailed("Couldn't change your notifications", e);
    }
  };
  return (
    <div className="space-y-1.5">
      <div role="radiogroup" aria-label="Notifications" className="inline-flex flex-wrap gap-0.5 rounded-md border border-line p-0.5">
        {LEVELS.map(([value, label]) => (
          <button
            key={value}
            type="button"
            role="radio"
            aria-checked={level === value}
            onClick={() => void choose(value)}
            className={`h-6 rounded px-2 text-[12px] transition-colors ${level === value ? "bg-fg/[0.08] text-fg" : "text-muted hover:text-fg"}`}
          >
            {label}
          </button>
        ))}
      </div>
      <p className="text-[12px] text-subtle">{LEVELS.find(([v]) => v === level)?.[2]}</p>
    </div>
  );
}
