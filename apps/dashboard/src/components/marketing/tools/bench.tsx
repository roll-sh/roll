import { Braces } from "lucide-react";
import type { CSSProperties, PointerEvent, ReactNode } from "react";
import { ClaudeLogo, CursorLogo, OpenAILogo } from "@/components/agents/provider-marks";
import { Link } from "@/components/link";
import type { Bench } from "@/lib/tools/bench";
import { toolBySlug, toolHref, TOOLS_INTRO, type ToolSlug } from "@/lib/tools/tools";
import { WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import { Bytes } from "./bytes";
import { Dial } from "./dial";
import { CrawlerHead } from "./heads";
import { Receipt, Row } from "./receipt";
import "./tools.css";
import "./bench.css";

/** A tool as it lies on the bench: the thing itself with its answer on it, and its name on the bench beside it. */
function Thing({ slug, hue, children }: { slug: ToolSlug; hue: string; children: ReactNode }) {
  const t = toolBySlug(slug)!;
  return (
    <Link href={toolHref(slug)} data-tool={slug} className={`tl-thing ${FOCUS}`} style={{ "--tl": hue } as CSSProperties}>
      <div aria-hidden className="tl-thing-art">{children}</div>
      <h2>{t.name}</h2>
      <p>{t.does}</p>
    </Link>
  );
}

const PLUGS = [[ClaudeLogo, "text-(--logo-claude)"], [CursorLogo, ""], [OpenAILogo, ""], [Braces, ""]] as const;
/** What the wheels show. Nobody's secret: a real one is only ever made in your own browser. */
const WHEELS = ["k7Qm", "Vx3e", "9LdT", "a2Hs", "Rf8w", "Zp4J", "6uCy", "nB5g"];

/** The dots under the pointer light up. Written to the element itself: nothing on the bench has to draw again for it. */
const light = (e: PointerEvent<HTMLDivElement>) => {
  const box = e.currentTarget.getBoundingClientRect();
  e.currentTarget.style.setProperty("--x", `${e.clientX - box.left}px`);
  e.currentTarget.style.setProperty("--y", `${e.clientY - box.top}px`);
};

export function ToolsBench({ of }: { of: Bench }) {
  return (
    <div className="tl-bench" onPointerMove={light}>
      <div className={`${WRAP} tl-bench-top`}>
        <div className="tl-bench-left">
          <div className="tl-bench-name">
            <h1>{TOOLS_INTRO.h1}</h1>
            <p>{TOOLS_INTRO.lead}</p>
          </div>
          <Thing slug="cron" hue="var(--kind-tasks-mark)">
            <Dial cron={of.cron.cron} next={510}><span>{of.cron.day}</span><b>{of.cron.time}</b><span>30 8 * * 1-5</span></Dial>
          </Thing>
          <Thing slug="mcp-config" hue="var(--kind-nosql-mark)">
            <div className="tl-b-strip">
              {PLUGS.map(([Logo, c], i) => <span key={i}><b><Logo className={`size-7 ${c}`} /></b></span>)}
            </div>
          </Thing>
          <Thing slug="ai-crawlers" hue="var(--kind-repo-mark)">
            <div className="tl-b-gate">
              <div>{of.bots.filter((b) => b.in).map((b) => <span key={b.token}><CrawlerHead token={b.token} owner={b.owner} size={64} className="w-full h-auto aspect-square" /></span>)}</div>
              <i><b>{of.bots.filter((b) => b.in).length} in, {of.bots.filter((b) => !b.in).length} out</b></i>
              <div>{of.bots.filter((b) => !b.in).map((b) => <span key={b.token}><CrawlerHead token={b.token} owner={b.owner} size={64} out className="w-full h-auto aspect-square" /></span>)}</div>
            </div>
          </Thing>
          <Thing slug="env-checker" hue="var(--kind-bucket-mark)">
            <div className="tl-b-env">
              {of.env.lines.map((l, i) => <p key={i} data-level={l.level}><i>{i + 1}</i><b>{l.name}</b>{l.value}</p>)}
              <em>{of.env.wrong} things</em>
            </div>
          </Thing>
          <Thing slug="secret-generator" hue="var(--kind-secrets-mark)">
            <div className="tl-b-wheels">{WHEELS.map((w, i) => <span key={w} style={{ "--i": i } as CSSProperties}>{w.split("").map((c) => <b key={c}>{c}</b>)}</span>)}</div>
          </Thing>
          <Thing slug="jwt-decoder" hue="var(--viz-2)">
            <div className="tl-b-jwt">
              {of.token.map((t, i) => <span key={i}><small>{["Header", "Payload", "Signature"][i]}</small>{t.slice(0, [26, 62, 30][i])}</span>)}
            </div>
          </Thing>
        </div>
        <div className="tl-bench-right">
          <Thing slug="github-actions-cost" hue="var(--kind-ci-mark)">
            <Receipt head="GitHub Actions" sub="400 runs">
              {of.bill.rows.map(([name, sum]) => <Row key={name} name={name} sum={sum} />)}
              <Row name="In the plan" sum={`−${of.bill.included}`} />
              <Row strong name="A month" sum={of.bill.total} />
            </Receipt>
          </Thing>
          <Thing slug="redis-memory" hue="var(--kind-redis)">
            <div className="tl-b-chip">
              <p><b>{of.memory.total}</b>A million keys, {of.memory.perKey} bytes each</p>
              <Bytes m={of.memory.m} each={1} wide={18} />
            </div>
          </Thing>
          <Thing slug="dockerfile" hue="var(--kind-postgres)">
            <div className="tl-b-ship"><pre>{of.docker.map((l, i) => {
              const [word, ...rest] = l.split(" ");
              return <span key={i}><b>{word}</b> {rest.join(" ")}{"\n"}</span>;
            })}</pre></div>
          </Thing>
          <Thing slug="llms-txt" hue="var(--kind-search-mark)">
            <div className="tl-b-card"><b>llms.txt</b><pre>{of.llms.join("\n")}</pre></div>
          </Thing>
        </div>
      </div>
    </div>
  );
}
