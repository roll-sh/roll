/** Waits that pass only while their scene is on screen: its frames move the clock (`step`). */
export class Clock {
  /** Seconds the scene has been on screen. */
  now = 0;
  private due: { at: number; go: () => void }[] = [];

  wait(seconds: number): Promise<void> {
    return new Promise((go) => this.due.push({ at: this.now + seconds, go }));
  }
  step(dt: number) {
    this.now += dt;
    const ready = this.due.filter((d) => d.at <= this.now);
    if (!ready.length) return;
    this.due = this.due.filter((d) => d.at > this.now);
    for (const d of ready) d.go();
  }
  /** Forgets every wait: whoever was waiting never goes on. */
  clear() {
    this.due = [];
  }
}
