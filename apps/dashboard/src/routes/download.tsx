import { createFileRoute } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { Installer } from "@/components/marketing/download/installer";
import { CHIPS, EveryVersion } from "@/components/marketing/download/versions";
import { InstallCommand } from "@/components/marketing/install";
import { WIDE, WRAP } from "@/components/marketing/layout";
import type { DesktopOs } from "@/lib/desktop-os";
import { desktopChip, desktopDownloads, linuxKind, pickDownload, type DesktopChip, type LinuxKind } from "@/lib/desktop-release";

export const Route = createFileRoute("/download")({
  loader: async () => {
    const [{ loadDesktopRelease }, { siteHead }] = await Promise.all([import("@/lib/desktop-release-server"), import("@/lib/site-pages")]);
    return { release: await loadDesktopRelease(), head: siteHead("/download") };
  },
  head: ({ loaderData }) => loaderData?.head ?? {},
  component: Download,
});

const TITLE: Record<DesktopOs, string> = { mac: "Pull roll onto your Mac.", win: "Pull roll onto your PC.", linux: "Pull roll onto your Linux box." };

function Download() {
  const { release } = Route.useLoaderData();
  const downloads = release ? desktopDownloads(release) : [];
  // The page is the same for everyone until the browser says what it runs on. Null after that is a phone.
  const [os, setOs] = useState<DesktopOs | null>(null);
  const [phone, setPhone] = useState(false);
  // Null until someone picks one or the browser tells: then it's the system's usual chip.
  const [chip, setChip] = useState<DesktopChip | null>(null);
  const [linux, setLinux] = useState<LinuxKind>("any");
  useEffect(() => {
    // The head has marked it already (`osMark`); in the app itself, with the app's own mark (`DESKTOP_MARK`).
    const { os: told, desktop } = document.documentElement.dataset;
    const mine = (told ?? desktop?.replace("win32", "win")) as DesktopOs | undefined;
    setPhone(!mine);
    if (!mine) return;
    setOs((was) => was ?? mine);
    if (mine === "linux") setLinux(linuxKind(navigator.userAgent));
    void desktopChip(navigator).then((said) => said && setChip((was) => was ?? said));
  }, []);
  const shown = os ?? "mac";
  const file = pickDownload(downloads, shown, chip ?? CHIPS[shown][0].chip, linux);

  return (
    <>
      <MarketingHeader />
      <main className="flex-1">
        <section className={`${WIDE} flex flex-col items-center pt-12 pb-20 sm:pt-14`}>
          <h1 className="max-w-6xl text-center text-5xl leading-[0.98] font-semibold tracking-[-0.06em] text-balance sm:text-[5rem]">{os ? TITLE[os] : "Pull roll onto your computer."}</h1>
          <p className="mt-5 max-w-3xl text-center text-[16px] sm:text-[18px] leading-relaxed text-balance text-muted">
            {phone ? "roll’s app is for computers. Open roll.sh/download on yours." : "Your projects and your coding agents in an app of their own. It tells you when an agent needs you."}
          </p>
          {release && file ? (
            <Installer
              version={release.version}
              downloads={downloads}
              file={file}
              pick={{
                os: shown,
                chip: file.chip,
                linux,
                set: (next) => {
                  if (next.os) {
                    setOs(next.os);
                    // A chip picked for one system says nothing about another computer.
                    if (next.os !== shown) setChip(null);
                  }
                  if (next.chip) setChip(next.chip);
                  if (next.linux) setLinux(next.linux);
                },
              }}
            />
          ) : (
            <p className="mt-8 text-[15px] text-muted">The downloads can’t be listed right now. Try again in a minute.</p>
          )}
        </section>
        <section className={`${WRAP} pb-20`}>
          {downloads.length > 0 && (
            <div className="border-t border-line pt-14">
              <h2 className="mb-8 text-2xl font-semibold tracking-[-0.04em]">Every version</h2>
              <EveryVersion downloads={downloads} />
            </div>
          )}
          <div className="mt-14 flex flex-wrap items-center justify-between gap-x-8 gap-y-4 border-t border-line pt-10">
            <p className="text-[15px] text-muted">Rather have only the command line?</p>
            <InstallCommand className="max-w-md" />
          </div>
        </section>
      </main>
      <MarketingFooter showInstall={false} />
    </>
  );
}
