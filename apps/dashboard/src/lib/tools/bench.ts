import { exampleJobs, onGitHub, usd } from "./actions";
import { CRAWLERS, EXAMPLE_ROBOTS, parseRobots, verdict, writeRobots } from "./crawlers";
import { nextRuns, parseCron, stamp, type Cron } from "./cron";
import { defaults, dockerfile } from "./dockerfile";
import { checkEnv, EXAMPLE_ENV } from "./env";
import { EXAMPLE_LLMS, writeLlms } from "./llms";
import { bytes, EXAMPLE_SHAPE, memory } from "./memory";
import { exampleToken } from "./jwt";

/**
 * What lies on the bench at `/tools`: each tool's own answer to its own example. Only the page's loader
 * runs it, so the page itself has none of the tools' code.
 */
export async function bench(now: number) {
  const cron = parseCron("30 8 * * 1-5") as Cron;
  const at = stamp(nextRuns(cron, "UTC", now, 1)[0]!.at, "UTC");
  const jobs = exampleJobs(now);
  const bill = onGitHub(jobs, 400, "free", false);
  const env = checkEnv(EXAMPLE_ENV, "");
  const robots = parseRobots(writeRobots(EXAMPLE_ROBOTS, { search: true, answers: true, training: false }));
  const m = memory(EXAMPLE_SHAPE, "redis-7.2");
  return {
    cron: { cron, day: at.day, time: at.time },
    bill: { rows: bill.lines.map((l) => [l.job.copies > 1 ? `${l.job.name}\u00a0×\u00a0${l.job.copies}` : l.job.name, usd(l.usd)] as const), included: usd(bill.included), total: usd(bill.total) },
    env: {
      lines: EXAMPLE_ENV.trimEnd().split("\n").slice(0, 12).map((text, i) => ({ name: text.includes("=") && !text.startsWith("#") ? text.slice(0, text.indexOf("=")) : text, value: text.includes("=") && !text.startsWith("#") ? text.slice(text.indexOf("=")) : "", level: env.findings.find((f) => f.line === i + 1)?.level })),
      wrong: env.findings.length,
    },
    token: (await exampleToken(now)).split("."),
    bots: CRAWLERS.map(({ token, owner, follows }) => ({ token, owner, in: verdict(robots, token, "/", follows).allowed })),
    llms: writeLlms(EXAMPLE_LLMS).split("\n").slice(0, 9),
    docker: dockerfile(defaults("node")).filter((b) => b.stage === "run").flatMap((b) => b.text.split("\n")),
    memory: { m, total: bytes(m.total), perKey: Math.round(m.perKey) },
  };
}
export type Bench = Awaited<ReturnType<typeof bench>>;
