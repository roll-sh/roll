import { useReducedMotion } from "@roll/brand";
import { useEffect, useRef, useState } from "react";
import { Link } from "@/components/link";
import { useByItself, useScript } from "./script";

/** The question from the first screen again, answered with a command and no file. */
export function Answer() {
  const scene = useRef<HTMLElement>(null);
  const start = useRef<HTMLAnchorElement>(null);
  const script = useScript();
  const calm = useReducedMotion();
  /** Nothing said, what you answered, and that it works. */
  const [at, setAt] = useState(0);
  const said = calm ? 2 : at;
  const byKeyboard = useRef(false);

  const answer = () => {
    setAt(1);
    script.start(async (wait) => {
      await wait(1500);
      setAt(2);
    });
  };
  useByItself(scene, 6500, answer);
  useEffect(() => {
    if (said && byKeyboard.current) start.current?.focus({ preventScroll: true });
    byKeyboard.current = false;
  }, [said]);

  return (
    <section ref={scene} className="sc-end" aria-label="The chat again">
      <div className="sc-thread" role="log">
        <p className="sc-from">
          Sam <i>now</i>
        </p>
        <p className="sc-bub">can you send me the .env?</p>
        <p className="sc-bub sc-me" data-late={said < 1 || undefined}>
          I added you to shop. Run this:
          <br />
          <code>roll run -p shop -- npm start</code>
        </p>
        <p className="sc-bub sc-ok" data-late={said < 2 || undefined}>
          it works, thanks
        </p>
      </div>
      <form
        className="sc-composer"
        data-done={said > 0 || undefined}
        onSubmit={(e) => {
          e.preventDefault();
          byKeyboard.current = e.currentTarget.contains(document.activeElement);
          if (!said) answer();
        }}
      >
        <span className="sc-typed">{said ? "No file this time." : "roll run -p shop -- npm start"}</span>
        {said ? (
          <Link ref={start} href="/dashboard" className="sc-go">
            Get started
          </Link>
        ) : (
          <button className="sc-go" type="submit">
            Send
          </button>
        )}
      </form>
      <p className="sc-foot">
        <span>Sam signed in once with roll login. roll run starts the app with its values, and saves none of them to a file.</span>
        <span>Every key on this page is made up.</span>
      </p>
    </section>
  );
}
