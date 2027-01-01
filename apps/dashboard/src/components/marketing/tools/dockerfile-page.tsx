import { FileCode2, Gem, Globe } from "lucide-react";
import { useMemo, useState, type ReactNode } from "react";
import { logos, type Logo } from "@/lib/logos";
import { asText, defaults, dockerfile, dockerignore, STACKS, type Block, type Manager, type Options, type Stack } from "@/lib/tools/dockerfile";
import { words } from "@/lib/tools/words/dockerfile";
import { WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import { useHash } from "./hash";
import { Asked, Copy, Line, Mistakes, Pick, Read, Switch, ToolPage } from "./kit";
import "./dockerfile.css";

const LOGO: Partial<Record<Stack, Logo>> = { node: "node", next: "nextjs", python: "python", go: "go", rust: "rust" };
const ICON = { static: Globe, ruby: Gem, php: FileCode2 } as const;

function Sign({ stack }: { stack: Stack }) {
  const id = LOGO[stack];
  if (!id) {
    const Icon = ICON[stack as keyof typeof ICON];
    return <Icon size={24} strokeWidth={1.5} aria-hidden />;
  }
  const l = logos[id];
  return <svg aria-hidden viewBox="0 0 24 24" width={24} height={24} fill={l.color ?? "currentColor"}><path d={l.d} /></svg>;
}

/** The instruction at the start of a line in the page's colour. */
function paint(text: string): ReactNode {
  return text.split("\n").map((l, i) => {
    const m = /^([A-Z]{2,})(\s.*)$/.exec(l);
    return <span key={i}>{m ? <><b>{m[1]}</b>{m[2]}</> : l}{"\n"}</span>;
  });
}

function Steps({ blocks }: { blocks: readonly Block[] }) {
  return (
    <ol className="tl-steps">
      {blocks.map((b) => (
        <li key={b.text}>
          <pre>{paint(b.text)}</pre>
          <p>{b.why}</p>
        </li>
      ))}
    </ol>
  );
}

export function DockerfilePage() {
  const [o, setO] = useState<Options>(() => defaults("node"));
  const info = STACKS[o.stack];
  const blocks = useMemo(() => dockerfile(o), [o]);
  const text = asText(blocks);
  const ignore = dockerignore(o.stack);
  useHash({ for: o.stack, version: o.version, ...(info.managers.length && { with: o.manager }), ...(info.asks && { start: o.start }), port: String(o.port), ...(info.toggle && !o.toggle && { plain: "1" }) }, (was) => {
    const stack = was.get("for") as Stack;
    if (!Object.hasOwn(STACKS, stack)) return;
    const d = defaults(stack);
    const port = Number(was.get("port"));
    setO({
      stack,
      version: STACKS[stack].versions.find((v) => v === was.get("version")) ?? d.version,
      manager: STACKS[stack].managers.find((m) => m === was.get("with")) ?? d.manager,
      start: was.get("start")?.slice(0, 300) ?? d.start,
      port: Number.isInteger(port) && port > 0 && port < 65_536 ? port : d.port,
      toggle: was.get("plain") !== "1",
    });
  });

  return (
    <ToolPage slug="dockerfile" words={words} hue="var(--kind-postgres)">
      <div className={`${WRAP} pt-7 sm:pt-9`}>
        <div role="group" aria-label="What your app is written in" className="tl-stacks">
          {(Object.keys(STACKS) as Stack[]).map((s) => (
            <button key={s} type="button" aria-pressed={s === o.stack} onClick={() => setO({ ...defaults(s), port: o.port })} className={FOCUS}><Sign stack={s} /><span>{STACKS[s].name}</span></button>
          ))}
        </div>
        <div className="tl-docker-set">
          {info.versions.length > 1 && <div><span>Version</span><Pick label="Version" of={info.versions.map((v) => [v, v] as const)} at={o.version} pick={(version) => setO({ ...o, version })} /></div>}
          {info.managers.length > 0 && <div><span>Packages with</span><Pick<Manager> label="Package manager" of={info.managers.map((m) => [m, m] as const)} at={o.manager} pick={(manager) => setO({ ...o, manager })} /></div>}
          {info.asks && <Line label={info.asks} value={o.start} set={(start) => setO({ ...o, start })} mono className="tl-docker-start" />}
          <Line label="Port" value={o.port ? String(o.port) : ""} set={(p) => setO({ ...o, port: Math.min(65_535, Number(p.replace(/\D/g, ""))) })} mono className="tl-docker-port" />
          {info.toggle && <div className="self-end pb-2.5"><Switch on={o.toggle} set={(toggle) => setO({ ...o, toggle })}>{info.toggle}</Switch></div>}
        </div>
      </div>

      <div className={`${WRAP} pt-8 pb-16`}>
        <div className="flex items-center justify-between gap-3 pb-3">
          <h2 className="font-mono text-[15px]">Dockerfile</h2>
          <Copy text={text} label="Copy the Dockerfile" />
        </div>
        <section className="tl-image tl-image-build">
          <h3>Builds it, and stays behind</h3>
          <Steps blocks={blocks.filter((b) => b.stage === "build")} />
        </section>
        <section className="tl-image tl-image-run">
          <h3>What you ship</h3>
          <Steps blocks={blocks.filter((b) => b.stage === "run")} />
        </section>

        <div className="tl-ignore">
          <div>
            <h2 className="text-[clamp(1.35rem,4.5vw,1.75rem)] leading-tight font-semibold tracking-[-0.035em]">And its .dockerignore</h2>
            <p className="mt-2 max-w-[30rem] text-[15px] leading-relaxed text-muted">Put it beside the Dockerfile. Without it, COPY . . takes your .env and everything on your laptop that git doesn’t know about.</p>
            <Copy text={ignore} label="Copy the .dockerignore" className="mt-4" />
          </div>
          <pre tabIndex={0} aria-label=".dockerignore" className="tl-file rounded-[10px] bg-panel-2">{ignore}</pre>
        </div>
      </div>

      <div className="border-t border-line">
        <Read words={words} look="left" />
        <Mistakes words={words} look="side" />
        <Asked words={words} look="pairs" />
      </div>
    </ToolPage>
  );
}
