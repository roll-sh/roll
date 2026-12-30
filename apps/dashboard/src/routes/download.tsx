import { createFileRoute } from "@tanstack/react-router";
import { ArrowDownToLine } from "lucide-react";
import { useEffect, useState } from "react";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { HorizonScape } from "@/components/marketing/horizon-scape";
import { InstallCommand } from "@/components/marketing/install";
import { EYEBROW, WRAP } from "@/components/marketing/layout";
import { useMarkState } from "@/components/mark-state";
import { desktopDownloads, desktopOs, type DesktopOs } from "@/lib/desktop-release";
import { pageHead } from "@/lib/head";

export const Route = createFileRoute("/download")({
  loader: async () => (await import("@/lib/desktop-release-server")).loadDesktopRelease(),
  head: () => pageHead({ title: "Download", description: "roll for macOS, Windows and Linux: your projects and your coding agents in an app of their own." }),
  component: Download,
});

const SYSTEMS: { os: DesktopOs; name: string; needs: string }[] = [
  { os: "mac", name: "macOS", needs: "macOS 13 or later" },
  { os: "win", name: "Windows", needs: "Windows 10 or later" },
  { os: "linux", name: "Linux", needs: "An AppImage runs on most systems" },
];

const megabytes = (bytes: number) => `${Math.round(bytes / 1e6)} MB`;

const FOCUS = "outline-none focus-visible:ring-2 focus-visible:ring-accent/70";

function Download() {
  const { state } = useMarkState();
  const release = Route.useLoaderData();
  const downloads = release ? desktopDownloads(release) : [];
  // The page is the same for everyone until the browser says what it runs on.
  const [os, setOs] = useState<DesktopOs | null>(null);
  useEffect(() => setOs(desktopOs(navigator.userAgent, navigator.maxTouchPoints)), []);
  const mine = downloads.find((d) => d.os === os);
  const system = SYSTEMS.find((s) => s.os === os);

  return (
    <>
      <MarketingHeader />
      <main className="flex-1">
        <section className="relative isolate overflow-hidden">
          <HorizonScape state={state} horizon={0.74} sun={false} className="-z-10" />
          <div className={`rise ${WRAP} flex flex-col items-center pt-20 pb-44 text-center sm:pt-28 sm:pb-52`}>
            <h1 className="max-w-4xl text-5xl leading-[0.96] font-semibold tracking-[-0.06em] text-balance sm:text-[5.5rem]">Download roll</h1>
            <p className="mt-6 max-w-xl text-[16px] leading-relaxed text-muted sm:text-[18px]">
              Your projects and your coding agents in an app of their own. It runs agents on your computer and tells you when one needs you.
            </p>
            {release ? (
              <>
                <a
                  href={mine?.href ?? "#all"}
                  className={`mt-8 flex h-11 items-center gap-2.5 rounded-lg bg-fg px-5 text-[15px] font-medium tracking-[-0.01em] text-bg transition-colors duration-150 hover:bg-fg/85 ${FOCUS} ring-offset-2 ring-offset-bg`}
                >
                  <ArrowDownToLine className="size-4" strokeWidth={1.5} />
                  {mine && system ? `Download for ${system.name}` : "Choose your system"}
                </a>
                <p className="mt-4 text-[13px] text-subtle">
                  Version {release.version}
                  {mine && ` · ${mine.label} · ${megabytes(mine.size)}`}
                </p>
              </>
            ) : (
              <p className="mt-8 text-[15px] text-muted">The downloads can’t be listed right now. Try again in a minute.</p>
            )}
          </div>
        </section>

        {release && (
          <section id="all" className={`${WRAP} relative -mt-14 scroll-mt-20 pb-20 sm:-mt-20 sm:pb-24`}>
            <div className="grid gap-px overflow-hidden rounded-xl border border-line bg-line lg:grid-cols-3">
              {SYSTEMS.map((s) => (
                <div key={s.os} className="bg-panel p-6">
                  <h2 className="text-lg font-semibold tracking-[-0.03em]">{s.name}</h2>
                  <p className="mt-1 text-[13px] text-subtle">{s.needs}</p>
                  <ul className="-mx-2.5 mt-5">
                    {downloads
                      .filter((d) => d.os === s.os)
                      .map((d) => (
                        <li key={d.href}>
                          <a href={d.href} className={`group flex items-center gap-3 rounded-lg px-2.5 py-2.5 text-[14px] transition-colors duration-150 hover:bg-fg/[0.06] ${FOCUS}`}>
                            <span className="min-w-0 flex-1 truncate text-fg">
                              {d.label} <span className="text-subtle">{d.detail}</span>
                            </span>
                            <span className="font-mono text-[12px] text-subtle">{megabytes(d.size)}</span>
                            <ArrowDownToLine className="size-4 text-subtle transition-colors duration-150 group-hover:text-fg" strokeWidth={1.5} />
                          </a>
                        </li>
                      ))}
                  </ul>
                  {s.os === "win" && (
                    <p className="mt-4 text-[13px] leading-relaxed text-muted">
                      Windows may say it doesn’t know this app, because the installer isn’t signed yet. Choose More info, then Run anyway.
                    </p>
                  )}
                </div>
              ))}
            </div>
            <div className="mt-14 flex flex-col items-center text-center">
              <p className={EYEBROW}>Only the command line</p>
              <InstallCommand className="mt-4 max-w-md" />
            </div>
          </section>
        )}
      </main>
      <MarketingFooter showInstall={false} />
    </>
  );
}
