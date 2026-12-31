import { drawing } from "@roll/brand";
import { play, paint, still } from "../building/ticker";
import { fontsLoaded, type G } from "./draw";

type Listen = <K extends keyof HTMLElementEventMap>(type: K, on: (e: HTMLElementEventMap[K]) => void, options?: AddEventListenerOptions) => void;

/** The page's own colours as they are now, for what isn't a picture. */
export interface Look {
  dark: boolean;
  bg: string;
  panel: string;
  fg: string;
  muted: string;
  subtle: string;
  line: string;
  line2: string;
  accent: string;
}
const LIGHT = "(prefers-color-scheme: light)";
function lookOf(el: Element): Look {
  const of = getComputedStyle(el);
  const v = (name: string) => of.getPropertyValue(`--${name}`).trim() || "#808080";
  return { dark: !window.matchMedia(LIGHT).matches, bg: v("bg"), panel: v("panel"), fg: v("fg"), muted: v("muted"), subtle: v("subtle"), line: v("line"), line2: v("line-2"), accent: v("accent") };
}

/**
 * One of the page's canvases: made when it's nearly on screen, drawn only while it is, and only when
 * something in it moved. Each shows by itself what it does, once, and never after somebody `touched` it.
 */
export abstract class Stage {
  protected W = 0;
  protected H = 0;
  protected D = 1;
  protected g: G | null = null;
  protected look!: Look;
  protected clock = 0;
  protected dirty = true;
  protected touched = false;
  /** Enough of it is on screen to start by itself. */
  protected full = false;
  /** It has been measured and drawn. */
  protected open = false;
  private readonly off: (() => void)[] = [];
  private readonly timers = new Set<ReturnType<typeof setTimeout>>();

  constructor(
    protected readonly canvas: HTMLCanvasElement,
    /** The most pixels it draws for one of the screen's. */
    private readonly density = 2,
  ) {}

  /** Makes everything whose size follows the canvas's. */
  protected abstract build(): void;
  protected abstract tick(dt: number, now: number): void;
  protected abstract draw(g: G): void;
  protected ready() {}

  /** `failed` is told when the browser won't draw it. Answers what stops it. */
  start(failed?: () => void) {
    const guard = drawing(failed);
    let live = true;
    const near = new IntersectionObserver(
      guard((entries: IntersectionObserverEntry[]) => {
        if (!entries.some((e) => e.isIntersecting)) return;
        near.disconnect();
        void fontsLoaded().then(guard(() => live && this.begin(guard)));
      }),
      { rootMargin: "700px" },
    );
    near.observe(this.canvas);
    this.off.push(() => near.disconnect());
    return () => {
      live = false;
      this.off.forEach((stop) => stop());
      this.timers.forEach(clearTimeout);
    };
  }

  private begin(guard: ReturnType<typeof drawing>) {
    this.g = this.canvas.getContext("2d");
    this.measure();
    this.open = true;
    this.listen((type, on, options) => {
      const heard = guard(on);
      this.canvas.addEventListener(type, heard, options);
      this.off.push(() => this.canvas.removeEventListener(type, heard, options));
    });
    this.ready();
    this.off.push(
      play(this.canvas, (now, dt) => {
        this.clock += dt;
        this.tick(dt, now);
        if (!this.dirty) return;
        this.dirty = false;
        if (this.g) this.draw(this.g);
      }),
    );
    const seen = new IntersectionObserver(([e]) => (this.full = e.intersectionRect.height > Math.min(innerHeight, e.boundingClientRect.height) * 0.6), { threshold: Array.from({ length: 11 }, (_, i) => i / 10) });
    seen.observe(this.canvas);
    let resized: ReturnType<typeof setTimeout>;
    const size = new ResizeObserver(() => {
      if (this.canvas.clientWidth === this.W && this.canvas.clientHeight === this.H) return;
      clearTimeout(resized);
      resized = setTimeout(
        guard(() => {
          this.measure();
          this.change();
        }),
        90,
      );
    });
    size.observe(this.canvas);
    const themes = window.matchMedia(LIGHT);
    const themed = guard(() => {
      this.measure();
      this.change();
    });
    themes.addEventListener?.("change", themed);
    this.off.push(() => {
      themes.removeEventListener?.("change", themed);
      seen.disconnect();
      size.disconnect();
      clearTimeout(resized);
    });
  }

  private measure() {
    const { canvas } = this;
    this.W = canvas.clientWidth;
    this.H = canvas.clientHeight;
    this.D = Math.min(this.density, window.devicePixelRatio || 1);
    canvas.width = this.W * this.D;
    canvas.height = this.H * this.D;
    this.look = lookOf(canvas);
    this.build();
  }

  protected abstract listen(on: Listen): void;

  /** To be drawn again, under reduced motion too. */
  protected change() {
    this.dirty = true;
    paint();
  }
  protected after(ms: number, run: () => void) {
    const t = setTimeout(() => {
      this.timers.delete(t);
      run();
    }, ms);
    this.timers.add(t);
  }
  protected at(e: { clientX: number; clientY: number }): [number, number] {
    const b = this.canvas.getBoundingClientRect();
    return [e.clientX - b.left, e.clientY - b.top];
  }
  /** Nobody has done anything here, and it may move. */
  protected get alone() {
    return !this.touched && this.full && !still();
  }
}
export type { Listen };
