import { useRef, useState } from "react";
import type { Behaviour } from "@/lib/bot-motion";
import type { Logo } from "@/lib/logos";
import { BOTS } from "../../bots";
import { LiveBot } from "../../building/live-bot";
import { useByItself, useScript } from "../../secrets-page/script";
import { Logos, MAIN, Part } from "../kit";

/** Code that has a Postgres already, with the client's own API. Only the address in `.env` changes. */
const CODE: readonly { name: string; logo: Logo; file: string; code: string }[] = [
  { name: "Node", logo: "node", file: "orders.ts", code: `import pg from "pg";

const db = new pg.Client(process.env.DATABASE_URL);
await db.connect();

const { rows } = await db.query("select count(*) from orders");
console.log(rows[0].count);` },
  { name: "Python", logo: "python", file: "orders.py", code: `import os
import psycopg

with psycopg.connect(os.environ["DATABASE_URL"]) as db:
    row = db.execute("select count(*) from orders").fetchone()

print(row[0])` },
  { name: "Go", logo: "go", file: "orders.go", code: `db, err := pgx.Connect(ctx, os.Getenv("DATABASE_URL"))
if err != nil {
    return err
}
var count int
err = db.QueryRow(ctx, "select count(*) from orders").Scan(&count)
fmt.Println(count)` },
  { name: "Rust", logo: "rust", file: "orders.rs", code: `let url = std::env::var("DATABASE_URL")?;
let db = sqlx::PgPool::connect(&url).await?;

let count: i64 = sqlx::query_scalar("select count(*) from orders")
    .fetch_one(&db)
    .await?;
println!("{count}");` },
  { name: "psql", logo: "postgres", file: "a terminal", code: `psql "$DATABASE_URL"

select count(*) from orders;` },
];

type Phase = "asleep" | "waking" | "answered";
const DOING: Record<Phase, Behaviour> = { asleep: "asleep", waking: "running", answered: "done" };

/** The same code against the new address, and the database that sleeps until it's run. */
export function Connect() {
  const scene = useRef<HTMLDivElement>(null);
  const [at, setAt] = useState(0);
  const [phase, setPhase] = useState<Phase>("asleep");
  const script = useScript();
  const of = CODE[at];
  const run = () => {
    setPhase("waking");
    script.start(async (wait) => {
      await wait(1500);
      setPhase("answered");
      await wait(9000);
      if (!matchMedia("(prefers-reduced-motion: reduce)").matches) setPhase("asleep");
    });
  };
  const pick = (i: number) => {
    script.stop();
    setPhase("asleep");
    setAt(i);
  };
  useByItself(scene, 1400, run);

  return (
    <Part
      at="middle"
      title="Change the address. Keep the code."
      lede="Your driver, your ORM and psql already know how to talk to it. Five minutes after the last connection closes it falls asleep, and the next one wakes it."
    >
      <div ref={scene} className="mx-auto max-w-[56rem]">
        <div className="pl-over">
          <Logos label="Connect with" of={CODE} at={at} pick={pick} />
          <div className="pl-sleeper" data-asleep={phase === "asleep" || undefined}>
            <LiveBot seed={BOTS.otto.seed} color={BOTS.otto.color} doing={DOING[phase]} look={phase === "answered"} />
            {[0, 1, 2].map((i) => <i key={i} aria-hidden className="font-mono">z</i>)}
          </div>
        </div>
        <div className="pl-code">
          <p className="pl-env">
            <span>.env</span>
            <span className="truncate"><s>DATABASE_URL=postgres://localhost/shop</s></span>
            <span className="pl-new">DATABASE_URL=<em>postgres://….pg.us-east-1.roll.sh:5432/main?sslmode=require</em></span>
          </p>
          <div className="pl-file">
            <p>{of.file}</p>
            <pre key={of.name} className="rise">{of.code}</pre>
          </div>
          <div className="pl-run">
            <button type="button" onClick={run} className={MAIN}>Run it</button>
            <p aria-live="polite">
              {phase === "asleep" ? <span className="text-muted">Asleep. Nobody is connected.</span> : phase === "waking" ? <span className="shimmer">Waking up</span> : <b className="rise">4821</b>}
            </p>
          </div>
        </div>
      </div>
    </Part>
  );
}
