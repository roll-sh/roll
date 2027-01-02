import type { ReactNode } from "react";
import { Link } from "@/components/link";
import type { Tree } from "@/lib/code-api";
import { firstLine, shortId } from "@/lib/code-names";
import { ago } from "@/lib/time";
import { byKindThenName, EntryIcon } from "./entry-icon";
import { MessageTitle } from "./message-text";
import { blobHref, changesetHref, treeHref } from "./paths";

/**
 * The listing of one directory: name, the change that last touched it, and when. A card, or `flat`:
 * rows edge to edge in the files workspace, a little taller, each one a whole target.
 */
export function FileTable({ repo, rev, tree, now, header, flat = false }: { repo: string; rev: string; tree: Tree; now: number; header?: ReactNode; flat?: boolean }) {
  const entries = [...tree.entries].sort(byKindThenName);
  const parent = tree.path.includes("/") ? tree.path.slice(0, tree.path.lastIndexOf("/")) : "";
  const cell = flat ? "px-4 py-2.5 sm:px-5" : "px-4 py-2";
  const row = `group border-t border-line first:border-t-0 ${flat ? "transition-colors duration-150 hover:bg-fg/[0.04]" : "hover:bg-fg/[0.03]"}`;
  return (
    <section className={flat ? "border-b border-line" : "overflow-hidden rounded-xl border border-line bg-panel"}>
      {header}
      <table className="w-full table-fixed border-collapse text-[13px]">
        <colgroup>
          <col className="w-[38%] sm:w-[32%]" />
          <col />
          <col className="w-24" />
        </colgroup>
        <tbody>
          {tree.path && (
            <tr className={row}>
              <td colSpan={3} className={cell}>
                <Link href={treeHref(repo, rev, parent)} className="block font-mono leading-6 text-subtle hover:text-fg">
                  ..
                </Link>
              </td>
            </tr>
          )}
          {entries.map((e) => {
            // A folder holding only a folder opens at the end of the run (`src/main/java`).
            const href = e.kind === "dir" ? treeHref(repo, rev, e.fold ? `${e.path}/${e.fold}` : e.path) : e.kind === "submodule" ? null : blobHref(repo, rev, e.path);
            return (
              <tr key={e.path} className={row}>
                <td className={cell}>
                  <span className="flex min-w-0 items-center gap-2.5">
                    <EntryIcon kind={e.kind} name={e.name} />
                    {href ? (
                      <Link title={e.fold ? `${e.name}/${e.fold}` : e.name} href={href} className="block truncate leading-6 hover:underline">
                        {e.name}
                        {e.fold && <span className="text-subtle">/{e.fold}</span>}
                      </Link>
                    ) : e.submodule ? (
                      // A submodule: where it lives, at the commit it pins (GitHub's `name @ abc1234`).
                      <span className="flex min-w-0 items-baseline gap-1.5">
                        {e.submodule.url ? (
                          <a href={e.submodule.at ?? e.submodule.url} target="_blank" rel="noreferrer nofollow" title={e.submodule.url} className="truncate leading-6 hover:underline">
                            {e.name}
                          </a>
                        ) : (
                          <span title={e.name} className="truncate text-muted">{e.name}</span>
                        )}
                        <span className="shrink-0 font-mono text-[11.5px] text-subtle">@ {e.submodule.commit.slice(0, 7)}</span>
                      </span>
                    ) : (
                      <span title={e.name} className="truncate text-muted">{e.name}</span>
                    )}
                  </span>
                </td>
                <td className={`truncate text-muted ${cell}`}>
                  {e.last_change && (
                    <MessageTitle
                      text={firstLine(e.last_change.message) || "(no message)"}
                      repo={repo}
                      href={changesetHref(repo, e.last_change.changeset)}
                      className="leading-6 hover:text-fg"
                      title={`${shortId(e.last_change.changeset)} — ${firstLine(e.last_change.message)}`}
                    />
                  )}
                </td>
                <td className={`text-right text-[12px] whitespace-nowrap text-subtle tabular-nums ${cell}`}>
                  {e.last_change ? ago(e.last_change.time, now) : ""}
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
      {tree.last_change_limit && (
        <p className={`border-t border-line text-[11.5px] text-subtle ${cell}`}>
          {tree.last_change_limit === "entries"
            ? "Last changes aren't looked up in a folder of more than 200 entries."
            : tree.last_change_limit === "busy"
              ? "roll is busy, so some entries are without their last change just now."
              : "Entries without a last change were last changed before the newest 5,000 changesets."}
        </p>
      )}
    </section>
  );
}
