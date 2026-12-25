import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { Check, Copy, CornerDownLeft } from "lucide-react";
import { copyPlain } from "@/lib/clipboard";
import { useCopies } from "./here";
import { why } from "./why";
import "./resource.css";
import "./copy.css";

type Props = {
  text?: string;
  /** Asked for by the press. It leaves the clipboard by itself. */
  secret?: () => Promise<string>;
  /** What stands above it, where that can be switched and this stays (a branch, a tool). Switched or left before the value is in, nothing is copied and nothing is said. */
  of?: string;
  /** Left out with `what`, there's only the sign. */
  label?: string;
  what?: string;
  /** A word in a line, and not a button's shape. */
  plain?: boolean;
  className?: string;
  /** It has the focus already: Enter does it. */
  enter?: boolean;
  /** The focus went elsewhere in the page: it can go. Not while a copy is on its way, nor before "Copied" was read. */
  onLeft?: () => void;
  refused?: (why: string) => void;
};
/** Copies, and says so where it was pressed. */
export function CopyButton({ text, secret, of, what, label = what ? undefined : "Copy", plain, className = plain ? "" : "rp-button", enter, onLeft, refused }: Props) {
  const [result, set] = useState("");
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const copies = useCopies(of);
  const button = useRef<HTMLButtonElement>(null);
  const busy = useRef(false);
  useEffect(
    () => () => {
      clearTimeout(timer.current);
      busy.current = false;
    },
    [],
  );
  const left = () => {
    if (!onLeft || busy.current || !button.current || document.activeElement === button.current) return;
    if (document.hasFocus()) onLeft();
    // They're in another window: when they're back.
    else window.addEventListener("focus", left, { once: true });
  };
  useLayoutEffect(() => set(""), [of]);
  return (
    <button
      ref={button}
      type="button"
      className={"rp-copy " + (label ? className : "rp-place")}
      data-plain={plain || undefined}
      title={label ? undefined : what}
      aria-label={label ? undefined : result || what}
      onBlur={left}
      // Safari takes the focus from a button that's pressed with the mouse: it would be gone before the click.
      onMouseDown={onLeft && ((e) => e.preventDefault())}
      onClick={async () => {
        clearTimeout(timer.current);
        set("");
        busy.current = true;
        try {
          if (!secret) await copyPlain(text ?? "");
          else if (!(await copies(secret()))) return void (busy.current = false);
          set("Copied");
        } catch (e) {
          set("Not copied");
          refused?.(why(e));
        }
        clearTimeout(timer.current);
        timer.current = setTimeout(() => {
          set("");
          busy.current = false;
          left();
        }, 1650);
      }}
    >
      <i data-done={result === "Copied"}>
        <Copy />
        <Check />
      </i>
      {label && (
        <span aria-live="polite">
          <span data-now={!result}>{label}</span>
          <span data-now={!!result}>{result || "Copied"}</span>
        </span>
      )}
      {enter && <CornerDownLeft />}
    </button>
  );
}
