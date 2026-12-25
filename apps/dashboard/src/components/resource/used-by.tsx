import { Fragment } from "react";
import { usePageAddress } from "./address";
import { useOpenCard } from "./open";
import { opensPage } from "./page";

/** An app that uses what's open: its own page. */
export function AppLink({ id, name }: { id: string; name: string }) {
  const { link, leave } = usePageAddress();
  const href = opensPage("service") ? link({ card: "service:" + id, place: null, branch: null, range: null, to: null, at: null }) : `/dashboard/apps/${id}`;
  return (
    <a
      className="rp-app"
      href={href}
      onClick={(e) => {
        if (e.metaKey || e.ctrlKey || e.shiftKey) return;
        e.preventDefault();
        leave(href);
      }}
    >
      {name}
    </a>
  );
}
/** All of them in a sentence: "api and web use it", or what `one` and `all` say instead. Nothing when none does. */
export function UsedBy({ one = "uses it", all = "use it" }: { one?: string; all?: string }) {
  const { usedBy } = useOpenCard();
  if (!usedBy.length) return null;
  const named = usedBy.length > 4 ? usedBy.slice(0, 3) : usedBy;
  const more = usedBy.length - named.length;
  return (
    <span className="rp-users">
      {named.map((app, i) => (
        <Fragment key={app.id}>
          {i > 0 && (i === named.length - 1 && !more ? " and " : ", ")}
          <AppLink {...app} />
        </Fragment>
      ))}
      {more > 0 && ` and ${more} more`}
      {" " + (usedBy.length === 1 ? one : all)}
    </span>
  );
}
