import { render } from "@testing-library/react";
import { renderToString } from "react-dom/server";
import { afterEach, describe, expect, it } from "vitest";
import { BotAvatar } from "./bot-avatar";

const plain = window.matchMedia;
afterEach(() => {
  window.matchMedia = plain;
});

const eyeScaleY = (el: Element) => Number(/scale\([\d.]+ ([\d.]+)\)/.exec(el.querySelector("[data-part=eye]")?.getAttribute("transform") ?? "")?.[1] ?? 1);

describe("BotAvatar", () => {
  it("draws the state's pose from the first paint, and holds each state's pose still under reduced motion", () => {
    // The server's markup is the pose: a thinking head is tilted, its eyes up and aside.
    const html = renderToString(<BotAvatar owner="o" handle="ada" size={64} state="thinking" />);
    expect(html).toMatch(/data-part="features" transform="[^"]*rotate\(/);

    window.matchMedia = ((query: string) => ({ ...plain(query), matches: query.includes("reduce") })) as typeof window.matchMedia;
    const { container, rerender } = render(<BotAvatar owner="o" handle="ada" size={64} state="working" />);
    const pic = container.querySelector("[data-bot-avatar]")!;
    expect(eyeScaleY(pic)).toBe(1);

    rerender(<BotAvatar owner="o" handle="ada" size={64} state="failed" />);
    expect(pic.querySelector("[data-eyes]")?.getAttribute("data-eyes")).toBe("shut");
    expect(eyeScaleY(pic)).toBeLessThan(0.5);
    expect(pic.querySelector("[data-part=head]")?.getAttribute("transform")).toMatch(/translate\(0 [\d.]+\)/);
    expect(pic.querySelector("[data-ring]")?.getAttribute("data-ring")).toBe("failed");

    rerender(<BotAvatar owner="o" handle="ada" size={64} state="blocked" />);
    expect(eyeScaleY(pic)).toBeCloseTo(0.42, 2);
  });
});
