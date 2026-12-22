import { createFileRoute } from "@tanstack/react-router";
import { ArrowRight } from "lucide-react";
import { useEffect, useRef } from "react";
import { Link } from "@/components/link";
import { Bento } from "@/components/marketing/bento";
import { AgentsChapter, CodeChapter, DataChapter, HostingChapter, MessagingChapter, Shipped } from "@/components/marketing/chapters";
import { InstallCommand, MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { DitherScape } from "@/components/marketing/dither-scape";
import { Reveal } from "@/components/marketing/fx";
import { HowItWorks } from "@/components/marketing/how-it-works";
import { useSeen } from "@/components/marketing/in-view";
import { EYEBROW, H2, WRAP } from "@/components/marketing/layout";
import { Numbers } from "@/components/marketing/numbers";
import { StageHero } from "@/components/marketing/stage-hero";
import { useMarkState } from "@/components/mark-state";
import { pageHead } from "@/lib/head";
import { PRODUCTS } from "@/lib/marketing";
import { ownStars } from "@/lib/own-stars";
import { homeOrApp, signedInHint } from "@/lib/public-pages";

export const Route = createFileRoute("/")({
  beforeLoad: () => homeOrApp(signedInHint()),
  loader: async () => ({ stars: await ownStars() }),
  head: () =>
    pageHead({
      description:
        "Give coding agents their own sandboxes and run production apps, databases, streams, and storage on roll’s serverless infrastructure.",
      og: {
        title: "roll · From sandbox to production",
        description: "Coding agents, hosted sandboxes, and the serverless infrastructure to run what you ship.",
        type: "website",
      },
    }),
  component: Home,
});

function Home() {
  return (
    <>
      <MarketingHeader stars={Route.useLoaderData().stars} />
      <main className="flex-1">
        <StageHero />
        <Products />
        <Overview />
        <DataChapter />
        <MessagingChapter />
        <HostingChapter />
        <CodeChapter />
        <AgentsChapter />
        <Measured />
        <Recent />
        <Closing />
      </main>
      <MarketingFooter />
    </>
  );
}

/** Every product on one screen: what it is, what it replaces, and a drawing of what it does. */
function Products() {
  return (
    <section id="products" className="scroll-mt-16 border-t border-line">
      <div className={`${WRAP} py-24 sm:py-32`}>
        <Reveal className="grid gap-6 lg:grid-cols-2 lg:gap-20">
          <div>
            <p className={EYEBROW}>{PRODUCTS.length} products · one daemon</p>
            <h2 className={`mt-4 ${H2}`}>Everything your app runs on.</h2>
          </div>
          <div className="lg:pt-9">
            <p className="max-w-lg text-[16.5px] leading-relaxed text-muted text-pretty">
              Each product speaks the protocol you already use, branches like code, and costs nothing while it sleeps. Start with one, or run them all.
            </p>
            <Link href="/products" className="mt-5 inline-flex items-center gap-1.5 text-[14px] text-fg transition hover:gap-2.5">
              All products <ArrowRight className="size-3.5" strokeWidth={1.5} />
            </Link>
          </div>
        </Reveal>
        <Reveal delay={100} className="mt-14">
          <Bento />
        </Reveal>
      </div>
    </section>
  );
}

/** How it holds together: a headline in the middle and the picture across the page, a request going through it. */
function Overview() {
  return (
    <section id="how" className="scroll-mt-16 border-t border-line">
      <div className="mx-auto w-full max-w-[112rem] px-5 py-24 sm:px-8 sm:py-36 lg:px-12">
        <Reveal className="text-center">
          <p className={EYEBROW}>How it works</p>
          <h2 className={`mx-auto mt-4 max-w-3xl ${H2}`}>One daemon, every product.</h2>
          <p className="mx-auto mt-5 max-w-2xl text-[16.5px] leading-relaxed text-muted text-pretty">
            roll answers each client in its own protocol, keeps the data in object storage, and runs nothing while nobody's asking.
          </p>
        </Reveal>
        <Reveal delay={120} className="mt-16 sm:mt-20">
          <HowItWorks />
        </Reveal>
      </div>
    </section>
  );
}

/** The measurements as rows, each drawn to scale beside what it's measured against. */
function Measured() {
  return (
    <section id="measured" className="scroll-mt-16 border-t border-line">
      <div className={`${WRAP} py-24 sm:py-32`}>
        <Reveal className="text-center">
          <p className={EYEBROW}>Measured</p>
          <h2 className={`mx-auto mt-4 max-w-3xl ${H2}`}>Fast at rest. Fast at work.</h2>
        </Reveal>
        <Reveal delay={100} className="mx-auto mt-16 max-w-6xl">
          <Numbers />
        </Reveal>
      </div>
    </section>
  );
}

function Recent() {
  return (
    <section id="shipped" className="scroll-mt-16 border-t border-line">
      <div className={`${WRAP} py-20 sm:py-24`}>
        <Reveal className="flex flex-wrap items-baseline justify-between gap-4">
          <h2 className="text-2xl font-semibold tracking-[-0.03em] text-fg sm:text-3xl">Recently shipped</h2>
          <Link href="/products" className="inline-flex items-center gap-1.5 text-[14px] text-fg transition hover:gap-2.5">
            All products <ArrowRight className="size-3.5" strokeWidth={1.5} />
          </Link>
        </Reveal>
        <Reveal delay={100} className="mt-8">
          <Shipped />
        </Reveal>
      </div>
    </section>
  );
}

/**
 * The last word, over the dithered landscape: Horizon comes up behind the ridge when the section
 * is first seen, and the shared mark plays a deploy, which lifts it and rings out from it.
 */
function Closing() {
  const ref = useRef<HTMLElement>(null);
  const seen = useSeen(ref);
  const { state, play } = useMarkState();
  useEffect(() => {
    if (seen) play([["deploying", 2400], ["success", 1600]]);
  }, [seen, play]);
  return (
    <section ref={ref} className="relative isolate overflow-hidden border-t border-line">
      <DitherScape state={state} className="-z-10" />
      <div className={`${WRAP} flex flex-col items-center pt-28 pb-[30rem] text-center sm:pt-32 sm:pb-[41rem]`}>
        <h2 className="max-w-3xl text-5xl leading-[0.98] font-semibold tracking-[-0.06em] text-balance sm:text-[5.5rem]">Start rolling.</h2>
        <p className="mt-6 max-w-md text-[16px] text-muted sm:text-[17px]">One command installs roll. Add --with-rolld to run the daemon yourself.</p>
        <div className="mt-9 flex w-full max-w-xl flex-col gap-3 sm:flex-row">
          <Link
            href="/dashboard"
            className="inline-flex shrink-0 items-center justify-center gap-1.5 rounded-lg bg-fg px-5 py-2.5 text-[13.5px] font-medium text-bg transition hover:opacity-85"
          >
            Open dashboard <ArrowRight className="size-3.5" strokeWidth={1.5} />
          </Link>
          <InstallCommand className="bg-bg/70 backdrop-blur" />
        </div>
      </div>
    </section>
  );
}
