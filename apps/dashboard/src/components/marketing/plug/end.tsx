import { Link } from "@/components/link";
import { WRAP } from "../layout";
import { many, useDb, type Keys } from "./keys";

/** The last word: how often they pulled the plug, and that it's all still there. */
export function End({ keys }: { keys: Keys }) {
  const { pulls, name } = useDb(keys);
  const times = pulls === 1 ? "once" : pulls === 2 ? "twice" : many(pulls, "time");
  return (
    <section className="rd-last" aria-labelledby="redis-start">
      <div className={WRAP}>
        <h2 id="redis-start">{pulls ? `You've pulled the plug ${times}. ${name.trim() ? `${name.trim()} is still here.` : "It's all still here."}` : "The plug's still in, up there. Go on, pull it."}</h2>
        <Link href="/dashboard" className="rd-big">
          Get started
        </Link>
        <p>Open a project in the dashboard, choose Add and then Redis.</p>
      </div>
    </section>
  );
}
