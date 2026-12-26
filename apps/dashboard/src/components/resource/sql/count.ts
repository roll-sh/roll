/** A count a question can wait two seconds for, and no longer: null then, and when it can't be known. */
export async function onceInTime(count: Promise<number>): Promise<number | null> {
  const n = await Promise.race([count.catch(() => NaN), new Promise<number>((late) => setTimeout(late, 2000, NaN))]);
  return Number.isNaN(n) ? null : n;
}
