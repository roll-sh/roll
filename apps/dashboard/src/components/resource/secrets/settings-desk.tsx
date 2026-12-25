import type { ReactNode } from "react";
import type { Environment, Overview } from "@/lib/secrets-api";
import { saving, setKnown, type Heard } from "@/lib/known";
import { useWorkspace } from "@/lib/workspace-store";
import type { PageProps } from "../page";
import { Line, useKept } from "../settings";
import { pathOf, useApi, type Project } from "./data";

/** What every part of the settings works with. */
export type Desk = ReturnType<typeof useDesk>;
export function useDesk(of: Project, { project, can }: Pick<PageProps, "project" | "can">) {
  const kept = useKept();
  const api = useApi(project.id);
  const base = pathOf(project.id);
  const { projects } = useWorkspace();
  const projectName = (id: string) => projects.find((p) => p.id === id)?.name ?? "a project you're not in";
  /** Shown at once, saved behind that, and put back by Undo or when the server says no. */
  function change<T>(show: (x: T) => void, send: (x: T) => Promise<unknown>, to: T, was: T, say?: string) {
    const go = async (x: T) => {
      show(x);
      await saving(base, () => send(x));
      of.changed();
    };
    void kept.save(() => go(to), { say, undo: () => go(was), back: () => show(was) });
  }
  const show = (part: Partial<Overview>) => setKnown<Overview>(base, (o) => ({ ...o, ...part }));
  const showEnv = (slug: string, part: Partial<Environment>) => setKnown<Overview>(base, (o) => ({ ...o, environments: o.environments.map((e) => (e.slug === slug ? { ...e, ...part } : e)) }));
  return { of, project, can, kept, api, base, change, show, showEnv, projectName };
}

/** Lines that are still being read, or couldn't be. */
export function Reading({ of, what }: { of: Pick<Heard<unknown>, "error" | "again" | "value">; what: string }) {
  if (of.value !== undefined) return null;
  return (
    <Line>
      <span>{of.error ? `Couldn't read ${what}` : "Looking…"}</span>
      {of.error && (
        <button className="ls-button" data-quiet onClick={() => void of.again()}>
          Try again
        </button>
      )}
    </Line>
  );
}

/** A form that stands where its button was. Escape closes it. */
export function Form({ children, send, close }: { children: ReactNode; send: () => void; close: () => void }) {
  return (
    <form
      className="ls-typing sk-form"
      onSubmit={(e) => {
        e.preventDefault();
        send();
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        close();
      }}
    >
      {children}
    </form>
  );
}
export const Cancel = ({ close }: { close: () => void }) => (
  <button className="ls-button" data-quiet type="button" onClick={close}>
    Cancel
  </button>
);

/** The choices there are, and the one that's set where it isn't one of them. */
export const withOwn = <T extends number>(options: readonly (readonly [T, string])[], value: T, say: (n: T) => string) =>
  options.some(([v]) => v === value) ? options : [...options, [value, say(value)] as const].sort((a, b) => (a[0] || Infinity) - (b[0] || Infinity));
