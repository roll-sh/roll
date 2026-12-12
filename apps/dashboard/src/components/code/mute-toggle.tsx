import { Bell, BellOff } from "lucide-react";
import { useEffect, useState } from "react";
import { codeApi } from "@/lib/code-api";
import { noticeFailed } from "@/lib/notice";
import { btn } from "../ui";

/**
 * A pull request's or issue's notifications for the signed-in person (GitHub's sidebar
 * Notifications): muted, only a mention of them reaches their inbox from it. Nothing shows until
 * the server says which it is.
 */
export function MuteToggle({ kind, id }: { kind: "change" | "work"; id: string }) {
  const [muted, setMuted] = useState<boolean | null>(null);
  useEffect(() => {
    let live = true;
    codeApi.muted(kind, id).then(
      (m) => live && setMuted(m.muted),
      () => {},
    );
    return () => {
      live = false;
    };
  }, [kind, id]);
  if (muted === null) return null;
  const flip = async () => {
    const on = !muted;
    setMuted(on);
    try {
      await codeApi.setMuted(kind, id, on);
    } catch (e) {
      setMuted(!on);
      noticeFailed(on ? "Couldn't mute it" : "Couldn't unmute it", e);
    }
  };
  return (
    <div className="space-y-1.5">
      <button type="button" aria-pressed={muted} onClick={() => void flip()} className={btn}>
        {muted ? <BellOff className="size-3.5" strokeWidth={1.5} /> : <Bell className="size-3.5" strokeWidth={1.5} />}
        {muted ? "Unmute" : "Mute"}
      </button>
      <p className="text-[12px] text-subtle">{muted ? "Only a mention of you reaches your inbox from here." : "Replies and what happens here reach your inbox."}</p>
    </div>
  );
}
