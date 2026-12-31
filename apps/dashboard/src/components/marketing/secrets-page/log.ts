/** A line of the project's audit log. `text` has the names of keys between backticks. */
export interface Line {
  at: number;
  text: string;
}

export const clock = (at: number) => new Date(at).toTimeString().slice(0, 8);

/** What the log had before the visitor came, by how long ago. */
export const BEFORE: readonly (readonly [secondsAgo: number, text: string])[] = [
  [3421, "Mara added `MAIL_TOKEN` in production"],
  [2210, "the checkout read 4 values in production"],
  [1385, "Jonas read `DATABASE_PASSWORD` in development"],
  [604, "Mara rolled staging back one change"],
];
