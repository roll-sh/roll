import type { Words } from "./type";
import { MACHINES, PLANS } from "../actions";

export const words: Words = {
  h1: "What a GitHub Actions workflow costs",
  lead: "Paste a workflow, say how long its jobs take and how often it runs, and read the month’s bill.",
  read: {
    title: "How GitHub counts",
    text: [
      "GitHub bills each job by itself, rounded up to a whole minute, at the price of its machine. A matrix of 6 is 6 jobs. Your plan’s included usage comes off the total: $12 a month on Free, which is 2,000 minutes of Linux with 2 CPUs.",
      "Public repositories pay nothing for the standard machines. Larger machines are always paid for, and never come off the included usage.",
    ],
    table: {
      caption: "GitHub’s prices for private repositories",
      head: ["Machine", "GitHub, a minute", "Minutes in Free’s $12"],
      rows: Object.values(MACHINES)
        .filter((m) => m.rate)
        .map((m) => [m.name, `$${m.rate.toFixed(3)}`, "larger" in m ? "none" : Math.floor(PLANS.free.included / m.rate + 1e-6).toLocaleString("en-US")]),
    },
  },
  mistakes: {
    title: "Where the money goes",
    list: [
      { title: "Many short jobs", text: "Ten jobs of 10 seconds are billed as ten minutes. Put them in one job, and it’s two." },
      { title: "macOS for everything", text: "A macOS minute costs as much as ten on Linux. Run only what needs a Mac there, and the rest on ubuntu-latest." },
      { title: "Old pushes still running", text: "Three pushes in a row are three full runs. concurrency with cancel-in-progress: true stops the older ones." },
      { title: "No timeout", text: "A job that hangs runs for 6 hours before GitHub stops it. Set timeout-minutes." },
    ],
  },
  questions: [
    { q: "How many free minutes does GitHub Actions have?", a: "Free accounts get $12 of usage a month in private repositories, which is 2,000 minutes on Linux with 2 CPUs or 193 on macOS. Pro and Team have $18, and Enterprise Cloud $300. In public repositories the standard machines are free." },
    { q: "Does GitHub round up each job or the whole workflow?", a: "Each job. A workflow with five jobs of 61 seconds is billed for 10 minutes, though it ran for 5 minutes and 5 seconds." },
    { q: "Are self-hosted runners free?", a: "GitHub charges nothing for minutes on your own machines. You pay for the machines." },
    { q: "Can this tell how long my jobs take?", a: "No. A workflow file doesn’t say. Open a recent run on GitHub, where each job’s time is shown, and type those in." },
  ],
  sources: [
    { name: "GitHub, runner pricing", url: "https://docs.github.com/en/billing/reference/actions-runner-pricing" },
    { name: "GitHub, included usage", url: "https://docs.github.com/en/billing/reference/product-usage-included" },
    { name: "GitHub, runner machines", url: "https://docs.github.com/en/actions/reference/runners/github-hosted-runners" },
  ],
};
