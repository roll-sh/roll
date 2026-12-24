import { expect, it } from "vitest";
import { lastLine } from "./terminal";

it("reads what a terminal said last: no colours, titles or cursor moves, and a progress line's latest state", () => {
  expect(lastLine("\x1b]0;build\x07\x1b[32m$\x1b[0m cargo test\r\n\x1b[1mtest result:\x1b[0m ok\r\n\r\n\x1b[?25h")).toBe("test result: ok");
  expect(lastLine("start\r\n 10%\r 55%\r")).toBe("55%");
  expect(lastLine("\r\n")).toBe("");
});
