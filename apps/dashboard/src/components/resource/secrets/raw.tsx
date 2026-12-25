import { ChevronRight } from "lucide-react";
import { useCallback, useState } from "react";
import { Line } from "../settings";
import { useCame } from "./came";
import { idOf, type Project } from "./data";
import { plainly, thing, type About } from "./reason";
import { useWho } from "./who";

/** The server's own words, for what roll has no sentence for. They're for whoever looks into it, so they wait to be asked for. */
export function Raw({ text }: { text: string }) {
  const [open, set] = useState(false);
  return (
    <div className="sk-raw">
      <button type="button" className="sk-link" aria-expanded={open} onClick={() => set(!open)}>
        The exact error
        <ChevronRight />
      </button>
      {open && <code>{text}</code>}
    </div>
  );
}

/** What's left of a reason under what the page says itself: the exact words, unless the sentence says it all. */
export function Exact({ of, about }: { of: string; about?: About }) {
  const plain = plainly(of, about);
  return !plain || plain.more ? <Raw text={of} /> : null;
}

/** Why, under a settings line: its one row has no room for a sentence. */
export function WhyLine({ of, about }: { of?: string | null; about?: About }) {
  if (!of) return null;
  const plain = plainly(of, about);
  return (
    <Line>
      <div className="sk-why-line">
        {plain?.says}
        <Exact of={of} about={about} />
      </div>
    </Line>
  );
}

/** Who and what a finding about a secret is about, by the names they have here. */
export function useAbout(project: string, of: Pick<Project, "secrets">) {
  const who = useWho();
  const came = useCame(project, of.secrets);
  return useCallback(
    (f: { environment: string; path: string; key: string }): About => {
      const link = of.secrets.find((s) => s.id === idOf(f.path, f.key))?.cells[f.environment]?.link;
      return { who, what: link ? thing(link, came) : undefined };
    },
    [who, came, of.secrets],
  );
}
