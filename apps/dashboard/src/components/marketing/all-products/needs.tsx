import { useEffect, useRef, useState } from "react";
import { ArrowRight } from "lucide-react";
import { Link } from "@/components/link";
import { productBySlug, productHref } from "@/lib/marketing";
import { WRAP } from "../layout";
import { useByItself, useScript } from "../secrets-page/script";
import { EXAMPLES, productFor, SAID } from "./need";
import { Thing } from "./things";
import { usePick } from "./use-pick";

/**
 * Finding one by what you need. A sentence to finish in your own words, the same said by somebody
 * who needs all of it, and beside them the thing that's for it.
 */
export function Needs() {
  const box = useRef<HTMLDivElement>(null);
  const [said, setSaid] = useState("");
  /** The example that's answered, and how much of the next one is typed. */
  const [example, setExample] = useState(EXAMPLES[0]);
  const [shown, setShown] = useState(EXAMPLES[0]);
  /** The product a phrase was pointed at for, until something else is typed. */
  const [pointed, setPointed] = useState<string | null>(null);
  const { tapped, link } = usePick(setPointed);
  const script = useScript();

  // In the middle of a word nothing fits yet: the last answer stays until somebody has stopped typing.
  const found = pointed ?? productFor(said || example);
  const [last, setLast] = useState(found);
  useEffect(() => {
    if (found) return setLast(found);
    const none = setTimeout(() => setLast(null), 700);
    return () => clearTimeout(none);
  }, [found, said]);
  const slug = found ?? last;
  const p = slug ? productBySlug(slug) : undefined;

  useByItself(box, 900, () => {
    script.start(async (wait) => {
      for (const words of [...EXAMPLES.slice(1), EXAMPLES[0]]) {
        await wait(2600);
        for (let n = 1; n <= words.length; n++) {
          setShown(words.slice(0, n));
          await wait(34);
        }
        setExample(words);
      }
    });
  }, () => {
    script.stop();
    setShown(example);
  }, 0.4);

  return (
    <section className="al-needs border-t border-line">
      <div className={`${WRAP} al-two`} ref={box} onPointerEnter={(e) => {
        if (e.pointerType !== "mouse") return;
        script.stop();
        setShown(example);
      }}>
        <div>
          <h2 className="sr-only">Find one by what you need</h2>
          <label className="al-ask">
            <span>I need</span>
            <input
              value={said} placeholder={shown} aria-label="I need" autoComplete="off" spellCheck={false} enterKeyHint="search"
              onChange={(e) => {
                setSaid(e.target.value);
                setPointed(null);
              }}
            />
          </label>
          <div className="al-said" data-some={slug ? true : undefined}>
            {SAID.map((line, i) => (
              <p key={i}>
                {line.map((part) =>
                  typeof part === "string" ? part : (
                    <Link key={part.slug} href={productHref(part.slug)} data-lit={part.slug === slug || undefined} {...link(part.slug)}>{part.words}</Link>
                  ),
                )}
              </p>
            ))}
          </div>
        </div>
        <div className="al-answer-side">
          {p ? <Answer key={p.slug} slug={p.slug} tapped={tapped === p.slug} asked={said !== ""} /> : (
            <p className="al-nothing" role="status">roll has nothing for that, or we call it something else. Try other words.</p>
          )}
        </div>
      </div>
    </section>
  );
}

/** Read out only when somebody `asked`: the examples go on by themselves. */
function Answer({ slug, tapped, asked }: { slug: string; tapped: boolean; asked: boolean }) {
  const p = productBySlug(slug)!;
  const [on, setOn] = useState(false);
  useEffect(() => {
    const go = setTimeout(() => setOn(true), 320);
    return () => clearTimeout(go);
  }, []);
  return (
    <Link href={productHref(slug)} data-pick className="al-found" onPointerEnter={() => setOn(true)}>
      <span className="al-stand"><Thing slug={slug} on={on} /></span>
      <span className="al-about" role={asked ? "status" : undefined} data-tapped={tapped || undefined}>
        <b>{p.name}{p.status && <span className="al-notyet"> not yet</span>}</b>
        <span>{p.what}</span>
        {p.status && <small>{p.status}</small>}
        <span className="al-open">Have a look <ArrowRight aria-hidden className="size-4" strokeWidth={1.5} /></span>
      </span>
    </Link>
  );
}
