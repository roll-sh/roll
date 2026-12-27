import { cameBack, COOKIE, MOST, now, same, type InProject } from "./repo-in-project";

function keep(all: readonly InProject[]) {
  const secure = location.protocol === "https:" ? "; Secure" : "";
  document.cookie = `${COOKIE}=${all.length ? encodeURIComponent(JSON.stringify(all.slice(0, MOST))) : ""}; Path=/${all.length ? "" : "; Max-Age=0"}; SameSite=Lax${secure}`;
}

/** Its card was opened: its own pages stand in this project from now on. */
export function openedFrom(is: InProject) {
  cameBack(is.repo);
  const all = now();
  const first = all[0];
  if (first && (Object.keys(is) as (keyof InProject)[]).every((k) => first[k] === is[k])) return;
  keep([is, ...all.filter((o) => !same(is.repo)(o))]);
}
/** The project is gone: its pages are the public ones again. */
export function leftProject(repo: string) {
  const all = now();
  if (all.some(same(repo))) keep(all.filter((o) => !same(repo)(o)));
}
