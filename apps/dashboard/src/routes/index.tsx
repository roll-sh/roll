import { createFileRoute } from "@tanstack/react-router";
import { ArrowRight } from "lucide-react";
import { Link } from "@/components/link";
import { Bento } from "@/components/marketing/bento";
import { InstallCommand, MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { BOTS } from "@/components/marketing/bots";
import { CiPrice } from "@/components/marketing/ci-price";
import { CrewSides, Peek } from "@/components/marketing/crew-sides";
import { DitherScape } from "@/components/marketing/dither-scape";
import { H2, WRAP } from "@/components/marketing/layout";
import { PreviewChat } from "@/components/marketing/preview-chat";
import { SandboxPrice } from "@/components/marketing/sandbox-price";
import { StageHero } from "@/components/marketing/stage-hero";
import { useMarkStateValue } from "@/components/mark-state";
import { pageHead } from "@/lib/head";
import { homeOrApp, signedInHint } from "@/lib/public-pages";

export const Route = createFileRoute("/")({
  beforeLoad: () => homeOrApp(signedInHint()),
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
      <MarketingHeader />
      <main className="flex-1">
        <StageHero />
        <Products />
        <CrewSides />
        {/* Not on roll.sh until runs-on: roll is open to everyone and its 17 minutes are measured live. */}
        {import.meta.env.DEV && <CiPrice />}
        <PreviewChat />
        <SandboxPrice />
        <Start />
      </main>
      <MarketingFooter showInstall={false} />
    </>
  );
}

function Products() {
  return (
    <section id="products" className="relative scroll-mt-16 overflow-hidden border-t border-line">
      <Peek bot={BOTS.zed} side="right" className="top-24" />
      <div className={`${WRAP} py-20 sm:py-28`}>
        <div className="mb-10 grid items-center gap-5 sm:mb-14 lg:grid-cols-2 lg:gap-16">
          <h2 className={H2}>Go live faster with a fully serverless stack.</h2>
          <div>
            <p className="max-w-xl text-[16px] leading-relaxed text-pretty text-muted sm:text-[18px]">
              Host your app, databases, files and background jobs in one project. In our tests, a Node app went live in <strong className="font-medium text-fg">11.1 seconds</strong> and a suspended service resumed in <strong className="font-medium text-fg">13 ms</strong>.
            </p>
            <Link href="/products" className="mt-4 inline-flex items-center gap-2 text-[14px] font-medium hover:text-accent">
              All products <ArrowRight className="size-4" strokeWidth={1.5} />
            </Link>
          </div>
        </div>
        <Bento />
      </div>
    </section>
  );
}

function Start() {
  const state = useMarkStateValue();
  return (
    <section className="relative isolate overflow-hidden border-t border-line">
      <div className={`${WRAP} flex flex-col items-center pt-20 text-center sm:pt-28`}>
        <h2 className="text-5xl leading-none font-semibold tracking-[-0.05em] text-balance sm:text-[5rem]">Start rolling.</h2>
        <p className="mt-5 text-[16px] text-balance text-muted sm:text-[18px]">Open the dashboard or install the CLI to deploy from your terminal.</p>
        <div className="mt-8 flex w-full max-w-xl flex-col gap-3 sm:flex-row">
          <Link href="/dashboard" className="inline-flex h-11 shrink-0 items-center justify-center gap-2 rounded-lg bg-fg px-5 text-[14px] font-medium text-bg hover:opacity-85">
            Open dashboard <ArrowRight className="size-4" strokeWidth={1.5} />
          </Link>
          <InstallCommand wrap />
        </div>
      </div>
      <div className="relative h-[24rem] sm:h-[32rem]">
        <DitherScape state={state} />
      </div>
    </section>
  );
}
