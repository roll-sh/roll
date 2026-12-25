import { useEffect, useState, type ReactNode } from "react";
import { Check, CircleAlert, GitPullRequest, Rocket } from "lucide-react";
import { Link } from "@/components/link";
import { ShellDialog } from "@/components/lazy-dialogs";
import { codeApi, type Change, type Compare, type FileDiff } from "@/lib/code-api";
import { parsePatch } from "@/lib/diff";
import { callQuiet } from "@/lib/roll-api";
import { Button } from "../states";
import { comparePath } from "./data";
import type { Landing } from "./landings";
import { useNames } from "./line";
import { listed, when, whyOf } from "./words";

/** Where a file was changed, as lines of one of its two sides. Something put between two lines has no length. */
function touched(patch: string, side: "old" | "new"): [number, number][] {
  const all: [number, number][] = [];
  let at = 1;
  let open: [number, number] | undefined;
  for (const l of parsePatch(patch)) {
    if (l.kind === "hunk") {
      const [, start, count] = l.text.match(side === "old" ? /-(\d+)(?:,(\d+))?/ : /\+(\d+)(?:,(\d+))?/) ?? [];
      at = Number(start) + (count === "0" ? 1 : 0);
    }
    if (l.kind === "hunk" || l.kind === "ctx") {
      open = undefined;
      if (l.kind === "ctx") at++;
    } else if (l.kind !== "note") {
      if (!open) all.push((open = [at, at]));
      if (l.kind === (side === "old" ? "del" : "add")) open[1] = ++at;
    }
  }
  return all;
}
/** The files where what came after a landing changed the same lines, so that taking it out again conflicts. */
export function inTheWay(landing: readonly FileDiff[], since: readonly FileDiff[]): string[] {
  return landing
    .filter((a) => {
      const b = since.find((f) => f.path === a.path || f.old_path === a.path);
      if (!b) return false;
      if (a.patch == null || b.patch == null) return true;
      const was = touched(a.patch, "new");
      return touched(b.patch, "old").some(([from, to]) => was.some(([start, end]) => from <= end && start <= to));
    })
    .map((f) => f.path);
}

type Props = {
  of: string;
  main: string;
  head: string;
  landing: Landing & { pull: NonNullable<Landing["pull"]> };
  /** The apps it was deployed to. */
  apps: readonly string[];
  open: boolean;
  close: () => void;
  made: (c: Change) => void;
  now: number;
};
/** What taking a landing out again does, said before it's done. */
export function Revert({ of, main, head, landing, apps, open, close, made, now }: Props) {
  const names = useNames();
  const [state, set] = useState<{ busy?: boolean; wrong?: string }>({});
  const { id, onto, pull } = landing;
  const [way, look] = useState<{ files: string[] } | "unknown">();
  useEffect(() => {
    if (!open) return;
    let gone = false;
    look(undefined);
    set({});
    const files = (from: string, to: string) => callQuiet<Compare>(comparePath(of, from, to)).then((c) => (c.files_truncated ? Promise.reject(new Error("too many files")) : c.files));
    (onto ? Promise.all([files(onto, id), id === head ? [] : files(id, head)]) : Promise.reject(new Error("the first commit"))).then(
      ([its, since]) => gone || look({ files: inTheWay(its, since) }),
      () => gone || look("unknown"),
    );
    return () => void (gone = true);
  }, [open, of, id, onto, head]);
  const revert = async () => {
    set({ busy: true });
    try {
      made(await codeApi.revertChange(pull.id));
      close();
    } catch (e) {
      set({ wrong: whyOf(e) });
    }
  };
  const files = way !== "unknown" ? way?.files : undefined;
  return (
    <ShellDialog
      open={open}
      onClose={close}
      busy={state.busy}
      title={`Revert “${landing.title}”?`}
      lead={`#${pull.number} by ${names.landed(landing)}, landed ${when(landing.at, now)}`}
      className="w-[min(480px,100%)]"
      footer={
        <div className="rr-answers">
          <Button onClick={close} disabled={state.busy}>
            Cancel
          </Button>
          <Button data-main="" autoFocus disabled={state.busy} onClick={() => void revert()}>
            {state.busy ? "Opening it…" : files?.length ? "Open it anyway" : "Open the pull request"}
          </Button>
        </div>
      }
    >
      <ul className="rr-will">
        <Will icon={<GitPullRequest />}>
          A new pull request takes it out. It&apos;s reviewed and lands like any other, and {main} stays red until then.
        </Will>
        {apps.length > 0 && (
          <Will icon={<Rocket />}>
            Once it lands, {listed(apps)} {apps.length > 1 ? "deploy" : "deploys"} again.
          </Will>
        )}
        {files?.length ? (
          <Will icon={<CircleAlert />} bad>
            It will conflict: later landings changed the same lines in {files.length > 3 ? `${files.length} files` : listed(files)}. It can land once somebody settles that on its branch.
          </Will>
        ) : (
          <Will icon={files ? <Check /> : <CircleAlert />}>{files ? "No later change to the same lines found." : way ? "Couldn't check whether later landings changed the same lines." : "Looking at what landed after it…"}</Will>
        )}
        {state.wrong && (
          <Will icon={<CircleAlert />} bad>
            No pull request was opened: {state.wrong} <Link href={`/${of}/changes/${pull.number}`}>Look at #{pull.number}</Link>
          </Will>
        )}
      </ul>
    </ShellDialog>
  );
}
const Will = ({ icon, bad, children }: { icon: ReactNode; bad?: boolean; children: ReactNode }) => (
  <li data-bad={bad || undefined} role={bad ? "alert" : undefined}>
    {icon}
    <span>{children}</span>
  </li>
);
