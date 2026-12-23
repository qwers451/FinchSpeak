import { piecesOf, movePaths, type Piece } from './chessBoard';

export interface ChessMotion {
  paths: ReturnType<typeof movePaths>;
  captured?: { square: string; piece: Piece };
  promotion?: Piece;
  landing: string;
  jump: boolean;
  duration: number;
}

// Infer captures from the confirmed position. En passant and promotion can happen
// away from the captured piece or change the identity of the travelling sprite.
export function planMotion(previous: string, fen: string, last: string): ChessMotion | undefined {
  const paths = movePaths(previous, last);
  if (!paths.length) return;
  const { from, to } = paths[0];
  const before = piecesOf(previous);
  const after = piecesOf(fen);
  const mover = before[from];
  if (after[to]?.color !== mover.color || after[from]) return;
  const lost = Object.keys(before).find(sq => before[sq].color !== mover.color && after[sq]?.color !== before[sq].color);
  const jump = mover.kind === 'n';
  const long = Math.max(Math.abs(to.charCodeAt(0) - from.charCodeAt(0)), Math.abs(Number(to[1]) - Number(from[1]))) > 3;
  const promotion = mover.kind === 'p' && after[to].kind !== 'p' ? mover : undefined;
  return {
    paths, landing: to, jump, promotion,
    duration: jump || long || promotion || paths.length > 1 ? 250 : 220,
    captured: lost ? { square: lost, piece: before[lost] } : undefined,
  };
}

const glide = 'cubic-bezier(0.32, 0.72, 0, 1)';
const settle = 'cubic-bezier(0.23, 1, 0.32, 1)';

// Slide the SVG and lift its inner drawing independently. One board update per move,
// no layout reads in the animation loop. Castling moves both pieces on the same clock.
export function playMotion(board: HTMLElement, motion: ChessMotion) {
  const animations: Animation[] = [];
  const { duration } = motion;
  const flights = motion.paths.map(({ from, to }) => {
    const start = board.querySelector<HTMLElement>(`[data-square="${from}"]`);
    const end = board.querySelector<HTMLElement>(`[data-square="${to}"]`);
    const piece = end?.querySelector('svg');
    if (!start || !end || !piece?.animate) return;
    return { piece, x: start.offsetLeft - end.offsetLeft, y: start.offsetTop - end.offsetTop };
  });

  for (const [i, flight] of flights.entries()) {
    if (!flight) continue;
    const { x, y, piece } = flight;
    const hop = motion.jump || i === 1;
    const sprite = motion.promotion ? board.querySelector<SVGSVGElement>('.chess-pawn-flight svg') : piece;
    if (!sprite) continue;
    const shape = sprite.querySelector('g');
    const tilt = Math.sign(-x) * (hop ? 8 : 2);
    const arrival = 'translate(0px, 0px)';
    const move = sprite.animate([
      { transform: `translate(${x}px, ${y}px)`, opacity: 1, easing: hop ? 'ease-in-out' : glide },
      { transform: arrival, opacity: 1, offset: .8 },
      { transform: arrival, opacity: motion.promotion ? 0 : 1 },
    ], { duration, fill: motion.promotion ? 'both' : 'backwards' });
    animations.push(move);
    if (shape) animations.push(shape.animate([
      { transform: 'none', easing: 'ease-out' },
      { transform: `translateY(${hop ? '-39%' : '-7%'}) rotate(${tilt}deg) scale(${hop ? 1.12 : 1.035})`, offset: .38, easing: 'ease-in-out' },
      { transform: hop ? 'scale(1.1,.89)' : 'scale(1.04,.96)', offset: .8, easing: settle },
      { transform: 'none' },
    ], { duration }));
    if (motion.promotion) animations.push(piece.animate([
      { opacity: 0, transform: 'scale(.9)', offset: 0 },
      { opacity: 0, transform: 'scale(.9)', offset: .68, easing: settle },
      { opacity: 1, transform: 'scale(1.15)', offset: .86 },
      { opacity: 1, transform: 'scale(1)' },
    ], { duration }));
  }
  return () => { for (const animation of animations) animation?.cancel(); };
}
