import { HorizonMark } from "@roll/brand";
import { useEffect, useReducer, useRef, useState, type CSSProperties } from "react";
import { GitHubMark } from "@/components/agents/brand-icons";
import type { BotColor } from "@/lib/bot-color";
import { play, still } from "../building/ticker";
import { edgeOf } from "./colors";
import { commitId } from "./commit-id";
import { CREW, type CrewId } from "./pusher";

interface Commit {
  id: string;
  message: string;
  /** Its bot's; the visitor's own has none. */
  color: BotColor | "mine";
  /** Whether it was there when the page opened. */
  old: boolean;
}

const ROW = 56;
const FIRST_AT = 1_798_675_200;
/** What the bots land while nobody types. */
const LANDS: readonly (readonly [CrewId, string])[] = [
  ["juno", "Count the cart, not the total"],
  ["bit", "Trim the Docker image"],
  ["nova", "Retry failed webhooks"],
  ["rex", "Export orders as CSV"],
  ["pip", "Find exact titles first"],
  ["kit", "Fix a typo"],
  ["clam", "Rotate the signing key"],
  ["otto", "Add a health check"],
];

/** The repository: what's on roll, and how much of it GitHub has. */
class Repo {
  commits: Commit[] = [];
  mirrored = 0;
  constructor() {
    for (const [who, message] of [["rex", "Start the shop"], ["pip", "Add a cart"], ["kit", "Show prices"]] as const) this.land(CREW[who].name, message, CREW[who].color, FIRST_AT + this.commits.length, true);
    this.mirror();
  }
  land(author: string, message: string, color: Commit["color"], time = Math.floor(Date.now() / 1000), old = false): Commit {
    const commit = { id: commitId({ parent: this.commits.at(-1)?.id ?? null, author, time, message }), message, color, old };
    this.commits.push(commit);
    return commit;
  }
  mirror() {
    this.mirrored = this.commits.length;
  }
}

/** The newest commits, each standing on the one before. */
function Pile({ commits, room }: { commits: Commit[]; room: number }) {
  const shown = commits.slice(-room - 2);
  const base = Math.max(0, shown.length - room);
  return (
    <ol className="cd-pile">
      {shown.map((c, i) => (
        <li key={c.id} data-old={c.old || undefined} style={{ ...(c.color === "mine" ? {} : edgeOf(c.color)), "--y": `${(base - i) * ROW}px` } as CSSProperties}>
          <div>
            <code>{c.id.slice(0, 7)}</code>
            <span>{c.message}</span>
          </div>
        </li>
      ))}
    </ol>
  );
}

/** What lands on roll is on GitHub a few seconds later, with the same ids. Write a commit and see. */
export function Mirror() {
  const both = useRef<HTMLDivElement>(null);
  const [repo] = useState(() => new Repo());
  const [, redraw] = useReducer((n: number) => n + 1, 0);
  const [room, setRoom] = useState(6);
  const [message, setMessage] = useState("");
  const [note, setNote] = useState("Connect a GitHub repo and it gets the same commits, with the same ids, a few seconds later.");
  const mine = useRef<Commit | null>(null);
  /** Seconds until a bot lands the next one, and until GitHub gets what it lacks. */
  const next = useRef({ land: 1.2, mirror: 0, lands: 0 });

  const mirror = () => {
    repo.mirror();
    if (mine.current) setNote(`GitHub has ${mine.current.id.slice(0, 7)} too: the same commit, with the same id.`);
    mine.current = null;
    redraw();
  };
  const onFrame = (dt: number) => {
    if (still()) return;
    const n = next.current;
    const r = both.current!.getBoundingClientRect();
    if (r.top > window.innerHeight * 0.5 || r.bottom < window.innerHeight * 0.4) return;
    if (n.lands < LANDS.length && (n.land -= dt) < 0) {
      const [who, text] = LANDS[n.lands++];
      n.land = 1.3 + Math.random();
      repo.land(CREW[who].name, text, CREW[who].color);
      redraw();
    }
    if (repo.mirrored === repo.commits.length) n.mirror = 0;
    else if ((n.mirror += dt) > 3) mirror();
  };
  const frame = useRef(onFrame);
  frame.current = onFrame;

  useEffect(() => {
    const el = both.current!;
    const measure = () => setRoom(Math.max(3, Math.floor((el.clientHeight * (el.clientWidth < 700 ? 0.4 : 0.44)) / ROW)));
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    const stop = play(el, (_, dt) => frame.current(dt));
    return () => {
      ro.disconnect();
      stop();
    };
  }, []);

  return (
    <section ref={both} className="cd-both" aria-label="roll and GitHub">
      <div className="cd-side cd-roll">
        <div className="cd-cap">
          <HorizonMark size={36} interactive={false} />
          <h2>
            Land it
            <br />
            on roll.
          </h2>
        </div>
        <Pile commits={repo.commits} room={room} />
      </div>
      <div className="cd-side cd-hub">
        <div className="cd-cap">
          <GitHubMark className="size-9" />
          <h2>
            It’s on
            <br />
            GitHub too.
          </h2>
        </div>
        <Pile commits={repo.commits.slice(0, repo.mirrored)} room={room} />
      </div>
      <div className="cd-type">
        <form
          onSubmit={(e) => {
            e.preventDefault();
            // From now on it's theirs: the bots stop.
            next.current.lands = LANDS.length;
            next.current.mirror = 0;
            const commit = repo.land("You", message.trim() || "Say hello", "mine");
            mine.current = commit;
            setMessage("");
            setNote(`${commit.id.slice(0, 7)} is a real id, worked out the way git does it.`);
            if (still()) mirror();
            else redraw();
          }}
        >
          <label htmlFor="code-message">-m</label>
          <input id="code-message" value={message} onChange={(e) => setMessage(e.target.value)} maxLength={60} autoComplete="off" spellCheck={false} placeholder="Write a commit" aria-label="Commit message" />
          <button type="submit">Commit</button>
        </form>
        <p aria-live="polite">
          <span>{note}</span>
        </p>
      </div>
    </section>
  );
}
