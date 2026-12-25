import { useState, type ReactNode } from "react";

const START = 20_000;

/** Text that can be a megabyte: how it begins, and all of it once somebody asks. */
export function Long({ text, children }: { text: string; children: (shown: string) => ReactNode }) {
  const [whole, show] = useState<string>();
  if (text.length <= START || whole === text) return children(text);
  return (
    <>
      {children(`${text.slice(0, START)}…`)}
      {"\n"}
      <button type="button" className="ns-follow" onClick={() => show(text)}>
        Show all of it
      </button>
    </>
  );
}
