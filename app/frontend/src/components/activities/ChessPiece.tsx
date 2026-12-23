import { Show } from 'solid-js';
import type { Piece, PieceKind } from './chessBoard';

// Original silhouettes on one 64-unit grid. Both sets share the same baseline.
const outlines: Record<PieceKind, string> = {
  p: 'M19 48c6-5 8-10 8-16-5-2-8-6-8-11a13 13 0 0 1 26 0c0 5-3 9-8 11 0 6 2 11 8 16Z',
  r: 'M15 48l6-7 1-16-7-5V8h8v7h6V8h6v7h6V8h8v12l-7 5 1 16 6 7Z',
  n: 'M14 48c4-8 13-11 16-20l-10 7-3 5-9-5 4-10 10-11 3-9 8 6 9-4-1 8c10 6 11 18 10 33Z',
  b: 'M15 48c8-5 11-9 11-13-6-2-10-7-8-13 1-5 7-11 14-16l5 4-9 12 3 3 10-11c4 4 6 8 5 12-1 5-5 8-8 9 0 4 3 8 11 13Z',
  q: 'M17 48l2-7L10 17l14 12 8-18 8 18 14-12-9 24 2 7Z',
  k: 'M16 48l3-9C11 32 7 26 11 20c4-6 12-4 18 2v-8h-6V8h6V3h6v5h6v6h-6v8c6-6 14-8 18-2 4 6 0 12-8 19l3 9Z',
};
const lines: Record<PieceKind, string> = {
  p: 'M25 32q7 2 14 0',
  r: 'M22 25h20M21 41h22',
  n: 'M35 42q10-12 4-21M21 23l3-2M13 32l1-1',
  b: 'M24 35q8 2 16 0M26 41h12',
  q: 'M19 41q13-4 26 0',
  k: 'M19 39q13-5 26 0M32 25v9',
};

export function ChessPiece(props: Piece) {
  return (
    <svg viewBox="0 0 64 64" class={`chess-piece ${props.color}`} aria-hidden="true"
      fill="currentColor" stroke="var(--piece-edge)" stroke-width="2.5" stroke-linejoin="round" stroke-linecap="round">
      <g>
        <path d={outlines[props.kind]} />
        <Show when={props.kind === 'q'}>
          <circle cx="10" cy="17" r="4" /><circle cx="32" cy="10" r="4" /><circle cx="54" cy="17" r="4" />
        </Show>
        <path d={lines[props.kind]} stroke="var(--piece-detail)" fill="none" stroke-width="2.4" />
        <path d="M14 48Q32 45 50 48l4 7v3H10v-3Z" />
        <path d="M16 53h32" fill="none" stroke="var(--piece-detail)" stroke-width="1.7" />
      </g>
    </svg>
  );
}
