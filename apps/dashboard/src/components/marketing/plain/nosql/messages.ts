import { BOTS } from "../../bots";

/** The six who write in the table, by the number a message has them under. */
export const WHO = [BOTS.juno, BOTS.bit, BOTS.otto, BOTS.rex, BOTS.zed, BOTS.clam];
export const ROOMS = ["kitchen", "garage", "roof", "garden", "attic", "lift"] as const;

const SAID = [
  "Who ate my sandwich?", "Not me.", "It was Rex.", "I’m on the roof.", "Why are you on the roof?", "The view.",
  "Can someone water the fern?", "Done.", "That was coffee.", "Found your keys.", "They were in the fridge.", "Who has the ladder?",
  "I need it back by four.", "The lift is stuck again.", "I’m in the lift.", "Coming.", "Is it raining?", "Only on the left side.",
  "We’re out of milk.", "I’ll get some.", "Oat, please.", "Did you hear that?", "It’s only the boiler.", "The boiler says hi.",
  "Whose bike is this?", "Mine now.", "Soup’s ready.", "Five minutes!", "Turn the lights off.", "I like them on.",
  "Has anyone seen Clam?", "Behind you.", "Lovely.", "Same time tomorrow?", "Yes, but quieter.", "Good night.",
];
const roll = (n: number, salt: number) => {
  let h = Math.imul((n ^ (n >>> 15)) + salt * 0x9e3779b1, 0x85ebca6b);
  h = Math.imul(h ^ (h >>> 13), 0xc2b2ae35);
  return (h ^ (h >>> 16)) >>> 0;
};

export type Message = { id: number; who: number; room: string; text: string };

/** The message in row `id`, the same one every time it's asked for. */
export const message = (id: number): Message =>
  id === 1 ? { id, who: 0, room: ROOMS[0], text: "Is this thing on?" } : { id, who: roll(id, 1) % WHO.length, room: ROOMS[roll(id, 2) % ROOMS.length], text: SAID[roll(id, 3) % SAID.length] };

export const grouped = (n: number) => n.toLocaleString("en-US");
