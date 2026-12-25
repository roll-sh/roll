import { Fragment } from "react";
import { useIt, type About } from "@/lib/access-about";
import { Link } from "../link";
import { Face } from "../resource/face";
import { ProjectIcon } from "../workspace/project-icon";

/** What a request is about, under its sentence: its mark, what it is and where, who uses it, and what goes with it. */
export function AboutIt({ about: { kind, logo, project, is, users, loses }, onOpen, size = 16 }: { about: About; onOpen?: () => void; size?: number }) {
  const named = users.length > 4 ? users.slice(0, 3) : users;
  return (
    <div className="flex items-start gap-2 text-muted">
      {(kind || project) && <span className="grid h-[1lh] shrink-0 place-items-center">{kind ? <Face kind={kind} logo={logo} size={size} /> : <ProjectIcon project={project!} className="size-4" />}</span>}
      <p className="min-w-0 [overflow-wrap:anywhere]">
        {is.charAt(0).toUpperCase() + is.slice(1)}.
        {named.length > 0 && " "}
        {named.map((u, i) => (
          <Fragment key={u.href + u.name}>
            {i > 0 && (i === named.length - 1 && named.length === users.length ? " and " : ", ")}
            <Link href={u.href} onClick={onOpen} className="text-fg underline decoration-line-3 underline-offset-2 hover:decoration-fg">
              {u.name}
            </Link>
          </Fragment>
        ))}
        {users.length > named.length && ` and ${users.length - named.length} more`}
        {users.length > 0 && ` ${useIt(users)}.`}
        {loses && <span className="text-fg"> {loses}</span>}
      </p>
    </div>
  );
}
