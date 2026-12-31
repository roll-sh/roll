import { File, Folder as FolderIcon } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { Logo } from "@/lib/logos";
import { BOTS } from "../../bots";
import { LiveBot } from "../../building/live-bot";
import { still } from "../../building/ticker";
import { useByItself, useScript } from "../../secrets-page/script";
import { Logos, MAIN, Part } from "../kit";

/**
 * Folders people have, the file in each that tells roll what it is (`tells`), what `roll up` says
 * it found, and what it does about it (crates/apps-build: node.rs, python.rs, go.rs, rust.rs).
 */
const FOLDERS: readonly { name: string; logo: Logo; files: string[]; tells: string; found: string; does: string }[] = [
  { name: "Next.js", logo: "nextjs", files: ["app/", "public/", "next.config.ts", "package.json"], tells: "package.json", found: "node (next)", does: "package.json says Next.js, so roll builds it and runs next start." },
  { name: "Node", logo: "node", files: ["src/", "package.json", "pnpm-lock.yaml"], tells: "package.json", found: "node", does: "package.json has a start script, so roll runs that." },
  { name: "Astro", logo: "astro", files: ["src/", "public/", "astro.config.mjs", "package.json"], tells: "package.json", found: "node (astro)", does: "package.json says Astro, so roll builds the pages and puts them online." },
  { name: "Python", logo: "python", files: ["app/", "pyproject.toml", "uv.lock"], tells: "pyproject.toml", found: "python (fastapi)", does: "pyproject.toml says FastAPI, so roll installs it and runs uvicorn." },
  { name: "Go", logo: "go", files: ["cmd/", "internal/", "go.mod", "go.sum"], tells: "go.mod", found: "go", does: "There’s a go.mod, so roll compiles it and runs the program." },
  { name: "Rust", logo: "rust", files: ["src/", "Cargo.toml", "Cargo.lock"], tells: "Cargo.toml", found: "rust", does: "There’s a Cargo.toml, so roll compiles it and runs the program." },
  { name: "Docker", logo: "docker", files: ["src/", "Dockerfile"], tells: "Dockerfile", found: "dockerfile", does: "There’s a Dockerfile, so roll does what it says." },
];

const COMMAND = "roll up";
const LAST = 4;

/** The folder you have, and the one command that puts it online, whatever it's written in. */
export function Folder() {
  const scene = useRef<HTMLDivElement>(null);
  const [at, setAt] = useState(0);
  // How far the command has got: typed, found, built, live.
  const [step, setStep] = useState(0);
  const [typed, setTyped] = useState(0);
  const script = useScript();
  const of = FOLDERS[at];
  const run = () => {
    setStep(1);
    setTyped(0);
    script.start(async (wait) => {
      for (let n = 1; n <= COMMAND.length; n++) {
        setTyped(n);
        await wait(80);
      }
      for (const [to, ms] of [[2, 450], [3, 900], [LAST, 2100]]) {
        await wait(ms);
        setStep(to);
      }
    });
  };
  const pick = (i: number) => {
    setAt(i);
    run();
  };
  useByItself(scene, 1000, run);
  // Nothing plays by itself under reduced motion: it stands there done.
  useEffect(() => {
    if (still()) run();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const live = step === LAST;

  return (
    <Part title="One command in the folder you have." lede="roll looks at your files, works out how to build and start them, and gives you an address. You don’t write any config first.">
      <div ref={scene}>
        <Logos label="What’s in the folder" of={FOLDERS} at={at} pick={pick} />
        <div className="pl-folder-run">
          <div className="pl-folder">
            <p><FolderIcon strokeWidth={1.5} />gelato</p>
            <ul key={of.name} aria-label="Files in the folder">
              {of.files.map((f, i) => (
                <li key={f} data-tells={(step >= 2 && f === of.tells) || undefined} className="rise" style={{ animationDelay: `${i * 50}ms` }}>
                  {f.endsWith("/") ? <FolderIcon strokeWidth={1.5} /> : <File strokeWidth={1.5} />}
                  {f}
                </li>
              ))}
            </ul>
            <p className="pl-does" data-on={step >= 2 || undefined}>{of.does}</p>
          </div>
          <div className="pl-terminal-side">
            <div className="pl-builder"><LiveBot seed={BOTS.juno.seed} color={BOTS.juno.color} doing={live ? "done" : step >= 2 ? "running" : "idle"} look={live || !step} /></div>
            <div className="pl-terminal">
              <p><i>$</i> {step ? COMMAND.slice(0, typed) : ""}{step < 2 && <span aria-hidden className="pl-caret" />}</p>
              {step >= 2 && <p className="rise">detected <b>{of.found}</b></p>}
              {step >= 2 && !live && <p className="shimmer">{step === 2 ? "sending your files" : "building"}</p>}
              <p aria-live="polite" className="pl-address" data-live={live || undefined}>{live ? <><b>✓</b> https://gelato.up.roll.site</> : ""}</p>
              <button type="button" onClick={run} className={MAIN}>{step ? "Run it again" : "Run it"}</button>
            </div>
          </div>
        </div>
      </div>
    </Part>
  );
}
