import { useState } from "react";
import { useHere } from "../here";
import { whyOf } from "./words";

/** The outside server's own words: read when somebody asks for them, and gone when this is left. */
export function Theirs({ name, read }: { name: string; read: () => Promise<string> }) {
  const [says, set] = useState<string>();
  const [busy, work] = useState(false);
  const here = useHere(() => set(undefined));
  const ask = async () => {
    work(true);
    const said = await read().catch(whyOf);
    work(false);
    if (here()) set(said);
  };
  return says ? (
    <code className="mu-held mu-theirs">{says}</code>
  ) : (
    <button className="ls-button" disabled={busy} onClick={() => void ask()}>
      {busy ? "Asking…" : `Show what ${name} said`}
    </button>
  );
}
