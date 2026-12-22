import type { ChessColor } from '../../types';

export type PieceKind = 'k' | 'q' | 'r' | 'b' | 'n' | 'p';
export type Piece = { kind: PieceKind; color: ChessColor };

const FILES = 'abcdefgh';

/** Called only for one new move. Use the old board so a promotion and castle are unambiguous. */
export function movePaths(fen: string, uci: string) {
  const from = uci.slice(0, 2);
  const to = uci.slice(2, 4);
  const piece = piecesOf(fen)[from];
  if (!piece || !/^[a-h][1-8][a-h][1-8][qrbn]?$/.test(uci)) return [];
  const moves = [{ from, to }];
  if (piece.kind === 'k' && from[0] === 'e' && (to[0] === 'g' || to[0] === 'c')) {
    const short = to[0] === 'g';
    moves.push({ from: (short ? 'h' : 'a') + from[1], to: (short ? 'f' : 'd') + from[1] });
  }
  return moves;
}

/** The pieces of a FEN position by square name ("e4"). */
export function piecesOf(fen: string): Record<string, Piece> {
  const pieces: Record<string, Piece> = {};
  fen.split(' ')[0].split('/').forEach((row, index) => {
    let file = 0;
    for (const char of row) {
      if (/\d/.test(char)) { file += Number(char); continue; }
      const kind = char.toLowerCase() as PieceKind;
      pieces[`${FILES[file]}${8 - index}`] = { kind, color: char === kind ? 'black' : 'white' };
      file += 1;
    }
  });
  return pieces;
}

/** Square names from the top left corner, as the side at the bottom sees the board. */
export function squaresFor(bottom: ChessColor): string[] {
  const squares = Array.from({ length: 64 }, (_, i) => `${FILES[i % 8]}${8 - Math.floor(i / 8)}`);
  return bottom === 'white' ? squares : squares.reverse();
}

export const isDark = (square: string): boolean => (FILES.indexOf(square[0]) + Number(square[1])) % 2 === 1;

/** Where the piece on `from` may go, each square once (promotions share one). */
export const targetsOf = (legal: readonly string[], from: string): string[] =>
  [...new Set(legal.filter((move) => move.startsWith(from)).map((move) => move.slice(2, 4)))];

/** Moves in pairs, as a score sheet shows them. */
export function moveRows(moves: readonly string[]): { number: number; white: string; black?: string }[] {
  return Array.from({ length: Math.ceil(moves.length / 2) }, (_, i) => ({ number: i + 1, white: moves[i * 2], black: moves[i * 2 + 1] }));
}
