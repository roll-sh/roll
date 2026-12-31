/**
 * A stream of moves: the game Paul Morphy played at the Paris opera in 1858. `MOVES[i]` is the
 * event at offset i, as it's written down and as it's played (from, to).
 */
const GAME = `e4 e2e4,e5 e7e5,Nf3 g1f3,d6 d7d6,d4 d2d4,Bg4 c8g4,dxe5 d4e5,Bxf3 g4f3,Qxf3 d1f3,dxe5 d6e5,Bc4 f1c4,Nf6 g8f6,Qb3 f3b3,Qe7 d8e7,Nc3 b1c3,c6 c7c6,Bg5 c1g5,b5 b7b5,Nxb5 c3b5,cxb5 c6b5,Bxb5+ c4b5,Nbd7 b8d7,O-O-O e1c1,Rd8 a8d8,Rxd7 d1d7,Rxd7 d8d7,Rd1 h1d1,Qe6 e7e6,Bxd7+ b5d7,Nxd7 f6d7,Qb8+ b3b8,Nxb8 d7b8,Rd8# d1d8`;
export const MOVES = GAME.split(",").map((m) => {
  const [says, squares] = m.split(" ");
  return { says, from: squares.slice(0, 2), to: squares.slice(2) };
});

export type Kind = "p" | "n" | "b" | "r" | "q" | "k";
export type Piece = { id: number; kind: Kind; white: boolean; /** Its square, or none once it's taken. */ on: string | null };

const BACK: readonly Kind[] = ["r", "n", "b", "q", "k", "b", "n", "r"];
const SET: readonly Piece[] = [1, 2, 7, 8].flatMap((rank) =>
  BACK.map((kind, i) => ({ id: rank * 8 + i, kind: rank === 1 || rank === 8 ? kind : ("p" as const), white: rank < 3, on: `${"abcdefgh"[i]}${rank}` })),
);

/** The board for somebody who has read this many moves. */
export function board(read: number): Piece[] {
  return MOVES.slice(0, read).reduce<Piece[]>((all, { says, from, to }) => {
    const next = all.map((p) => (p.on === to ? { ...p, on: null } : p.on === from ? { ...p, on: to } : p));
    return says === "O-O-O" ? next.map((p) => (p.on === "a1" ? { ...p, on: "d1" } : p)) : next;
  }, [...SET]);
}
