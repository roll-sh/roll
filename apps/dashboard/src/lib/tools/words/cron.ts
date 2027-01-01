import type { Words } from "./type";

export const words: Words = {
  h1: "Cron expressions in plain words",
  lead: "See what an expression says and when it runs next, in any time zone. Or write a sentence and get the expression.",
  read: {
    title: "How a cron expression is read",
    text: ["A cron expression has five fields: minute, hour, day of the month, month and day of the week. The job runs at every minute where all five match. The one exception is the two day fields: when both are set, either one is enough."],
    table: {
      caption: "The five fields, in order",
      head: ["Field", "Values", "For example"],
      rows: [
        ["Minute", "0 to 59", "*/15 is every 15 minutes"],
        ["Hour", "0 to 23", "9-17 is 9:00 to 17:00"],
        ["Day of the month", "1 to 31", "1,15 is the 1st and the 15th"],
        ["Month", "1 to 12, or JAN to DEC", "6-8 is June to August"],
        ["Day of the week", "0 to 7, or SUN to SAT. 0 and 7 are both Sunday", "1-5 is Monday to Friday"],
      ],
    },
  },
  mistakes: {
    title: "What goes wrong",
    list: [
      { title: "A * where a 0 belongs", text: "* 9 * * * runs 60 times, every minute from 09:00 to 09:59. 0 9 * * * runs once." },
      { title: "Both day fields at once", text: "0 9 1 * 1 runs on the 1st of the month and on every Monday. It doesn’t wait for a 1st that is a Monday." },
      { title: "The server’s own clock", text: "Cron uses its machine’s time zone, and most servers are on UTC. 0 9 * * * there is 10:00 in Berlin in winter and 11:00 in summer." },
      { title: "A % in the command", text: "In a crontab, % means a new line. Write \\% instead, or date +%F in your command breaks it." },
    ],
  },
  questions: [
    { q: "What happens to a cron job when the clocks change?", a: "With Debian’s cron, a job at a set time that the clock skips runs right after the change, and one whose time comes twice runs the first time only. A job with * in its minute or hour follows the new time at once. Kubernetes leaves the skipped run out. GitHub Actions moves it to the next time that exists, if the schedule names a time zone." },
    { q: "What is the cron expression for every 5 minutes?", a: "*/5 * * * * runs every 5 minutes. It’s also the shortest gap GitHub Actions allows. Cron itself goes down to every minute, * * * * *." },
    { q: "How do I run a job on the last day of the month?", a: "Cron has no word for it. Run it on days 28 to 31 and check the date first: 0 9 28-31 * * [ \"$(date -d tomorrow +\\%d)\" = 01 ] && your-command. That’s for GNU date, which Linux has." },
    { q: "Is cron the same in Kubernetes and GitHub Actions?", a: "The five fields are the same. Kubernetes uses its controller’s time zone unless you set .spec.timeZone. GitHub Actions uses UTC unless the schedule has a timezone, and can start late when many jobs are due, above all at the start of an hour." },
  ],
  sources: [
    { name: "Debian, crontab(5)", url: "https://manpages.debian.org/trixie/cron/crontab.5.en.html" },
    { name: "Debian, cron(8)", url: "https://manpages.debian.org/trixie/cron/cron.8.en.html" },
    { name: "Kubernetes, CronJob", url: "https://kubernetes.io/docs/concepts/workloads/controllers/cron-jobs/" },
    { name: "GitHub, schedule", url: "https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#schedule" },
  ],
};
