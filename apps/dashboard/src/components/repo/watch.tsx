import { Eye, EyeOff } from "lucide-react";
import { useEffect, useState } from "react";
import { codeApi, type Repo, type WatchLevel } from "@/lib/code-api";
import { noticeFailed } from "@/lib/notice";
import { useViewer } from "@/lib/viewer";
import { Dropdown } from "./dropdown";

const LEVELS: { level: WatchLevel; name: string; hint: string }[] = [
  { level: "participating", name: "Participating", hint: "What you take part in, or are mentioned or asked to review in" },
  { level: "all", name: "All activity", hint: "Every pull request and issue opened here, every comment, every landing" },
  { level: "ignore", name: "Ignore", hint: "Only when you're mentioned" },
];

/** What of a repo reaches the person's inbox, and so their email (GitHub's Watch). For someone
 *  signed in; it shows at once and goes back if the API says no. */
export function WatchButton({ repo, className }: { repo: Repo; className: string }) {
  const viewer = useViewer();
  const [level, setLevel] = useState<WatchLevel | null>(null);
  const signedIn = viewer.status === "signed_in";
  useEffect(() => {
    if (!signedIn) return;
    let alive = true;
    codeApi.watching(repo.full_name).then((w) => alive && setLevel(w.level), () => {});
    return () => {
      alive = false;
    };
  }, [repo.full_name, signedIn]);
  if (!signedIn || level === null) return null;
  const choose = (next: WatchLevel) => {
    const was = level;
    setLevel(next);
    codeApi.watch(repo.full_name, next).catch((e) => {
      setLevel(was);
      noticeFailed("Your watch wasn't saved", e);
    });
  };
  const Icon = level === "ignore" ? EyeOff : Eye;
  return (
    <Dropdown
      className={className}
      panelClassName="w-72"
      label={
        <>
          <Icon className="size-3.5" />
          <span className="@max-[60rem]/bar:sr-only">{level === "all" ? "Watching" : level === "ignore" ? "Ignoring" : "Watch"}</span>
        </>
      }
    >
      <p className="text-[13px] font-semibold tracking-[-0.015em]">Notifications</p>
      <div role="radiogroup" aria-label="Watch this repo" className="mt-2 space-y-0.5">
        {LEVELS.map((l) => (
          <button
            key={l.level}
            type="button"
            role="radio"
            aria-checked={level === l.level}
            onClick={() => choose(l.level)}
            className={`flex w-full flex-col rounded-md px-2 py-1.5 text-left transition-colors hover:bg-fg/[0.06] ${level === l.level ? "bg-fg/[0.06]" : ""}`}
          >
            <span className="text-[13px] text-fg">{l.name}</span>
            <span className="text-[11.5px] text-subtle">{l.hint}</span>
          </button>
        ))}
      </div>
    </Dropdown>
  );
}
