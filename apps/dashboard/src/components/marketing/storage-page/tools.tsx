import { useEffect, useRef, useState } from "react";
import { Link } from "@/components/link";
import type { Head } from "../building/head";
import { LiveBot } from "../building/live-bot";
import { still } from "../building/ticker";
import { useInView } from "../in-view";
import { BOTS } from "./bots";

/** roll.sh's S3 address (docs/cloud/README.md): what `roll storage keys create` prints as AWS_ENDPOINT_URL. */
const ADDRESS = "https://s3.us-east-1.roll.site";
/** The same upload in five tools, as docs/storage/README.md has them. The line in the middle is the only new one. */
const TOOLS: { name: string; code: [before: string, address: string, after: string] }[] = [
  { name: "aws", code: ["aws s3 cp ./logo.svg s3://assets/ \\\n  ", `--endpoint-url ${ADDRESS}`, ""] },
  { name: "boto3", code: ['s3 = boto3.client(\n  "s3",\n  ', `endpoint_url="${ADDRESS}",`, '\n)\ns3.upload_file("logo.svg", "assets", "logo.svg")'] },
  { name: "rclone", code: ["[roll]\ntype = s3\nprovider = Other\n", `endpoint = ${ADDRESS}`, "\n\n$ rclone copy ./backups roll:assets/backups"] },
  { name: "JavaScript", code: ["const s3 = new S3Client({\n  ", `endpoint: "${ADDRESS}",`, '\n  region: "us-east-1",\n  forcePathStyle: true,\n});'] },
  { name: "mc", code: ["mc alias set roll ", ADDRESS, " \\\n  $AWS_ACCESS_KEY_ID $AWS_SECRET_ACCESS_KEY\nmc cp ./logo.svg roll/assets/"] },
];

/** Any S3 tool, with one line changed: Juno holds up the one you pick. */
export function Tools({ start }: { start: string }) {
  const section = useRef<HTMLElement>(null);
  const juno = useRef<Head>(null);
  const live = useInView(section, "-40% 0px");
  const [i, setI] = useState(0);
  const [touched, setTouched] = useState(false);
  const pick = (n: number) => {
    setTouched(true);
    if (n === i) return;
    setI(n);
    juno.current?.nod();
  };
  // Through all of them once, and back to the first.
  const [turn, setTurn] = useState(0);
  useEffect(() => {
    if (!live || touched || turn >= TOOLS.length || still()) return;
    const t = setTimeout(() => {
      setTurn(turn + 1);
      setI((turn + 1) % TOOLS.length);
      juno.current?.nod();
    }, 3400);
    return () => clearTimeout(t);
  }, [live, touched, turn]);
  const [before, address, after] = TOOLS[i].code;

  return (
    <section ref={section} className="st-tools" aria-labelledby="storage-tools">
      <div className="st-tools-in">
        <div className="st-tools-l">
          <h2 id="storage-tools">Keep your S3 tool. Give it a new address.</h2>
          <div className="st-names" role="group" aria-label="Choose a tool">
            {TOOLS.map((t, n) => (
              <button key={t.name} type="button" aria-pressed={n === i} onClick={() => pick(n)} onPointerEnter={(e) => e.pointerType === "mouse" && pick(n)}>
                {t.name}
              </button>
            ))}
          </div>
          <Link href={start} className="st-go">
            Create a bucket
          </Link>
        </div>
        <div className="st-tools-r">
          <LiveBot seed={BOTS.juno.seed} color={BOTS.juno.color} look head={juno} className="st-juno" />
          <div className="st-paper">
            <i aria-hidden />
            <i aria-hidden />
            <pre key={i}>
              {before}
              <mark>{address}</mark>
              {after}
            </pre>
          </div>
        </div>
      </div>
    </section>
  );
}
