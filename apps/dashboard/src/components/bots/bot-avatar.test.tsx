import { act, render, renderHook } from "@testing-library/react";
import { renderToString } from "react-dom/server";
import { afterEach, describe, expect, it } from "vitest";
import { assignLooks, seedOf, useBotLook } from "@/lib/bot-color";
import { BotAvatar } from "./bot-avatar";

const plain = window.matchMedia;
afterEach(() => {
  window.matchMedia = plain;
  assignLooks([]);
});

const eyeScaleY = (el: Element) => Number(/scale\([\d.]+ ([\d.]+)\)/.exec(el.querySelector("[data-part=eye]")?.getAttribute("transform") ?? "")?.[1] ?? 1);

describe("BotAvatar", () => {
  it("uses a teammate's saved face for a handle-only mention while keeping a picker preview independent", () => {
    const bot = { owner: "Acme", handle: "ada", id: "ada", created_at: 1 };
    const preview = { kind: "generated", seed: "lens", color: "teal" } as const;
    const { result } = renderHook(() => ({
      mention: useBotLook("acme", "Ada"),
      otherOwner: useBotLook("other", "ada"),
      picker: useBotLook("acme", "ada", preview),
    }));
    const original = result.current;
    for (const seed of ["first", "second"]) {
      const avatar = { kind: "generated", seed, color: "blue" } as const;
      act(() => assignLooks([{ ...bot, avatar }]));
      expect(result.current.mention).toMatchObject({ seed: seedOf(bot.owner, bot.handle, avatar), color: "blue" });
      expect(result.current.picker).toEqual(original.picker);
      expect(result.current.otherOwner).toEqual(original.otherOwner);
    }
    act(() => assignLooks([]));
    expect(result.current.mention).toEqual(original.mention);
  });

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
