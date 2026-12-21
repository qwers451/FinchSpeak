import { createEffect, createMemo, createSignal, For, on, Show } from 'solid-js';
import { t } from '../../i18n';
import { currentUser } from '../../stores/authStore';
import { personName } from '../../stores/ringStore';
import { sendActivity } from '../../stores/roomActivityStore';
import type { ChessColor, ChessEnd, ChessState } from '../../types';
import { Avatar, Button } from '../../ui';
import { isDark, moveRows, piecesOf, squaresFor, targetsOf, type PieceKind } from './chessBoard';

// U+FE0E keeps the pawn a text glyph; without it Windows may draw an emoji.
const GLYPHS: Record<PieceKind, string> = { k: '♚\uFE0E', q: '♛\uFE0E', r: '♜\uFE0E', b: '♝\uFE0E', n: '♞\uFE0E', p: '♟\uFE0E' };
const PIECE_NAMES: Record<PieceKind, string> = { k: 'king', q: 'queen', r: 'rook', b: 'bishop', n: 'knight', p: 'pawn' };
const ENDS: Record<ChessEnd, string> = {
  checkmate: 'Checkmate', resignation: 'Resignation', stalemate: 'Stalemate', repetition: 'Position repeated three times',
  fifty_moves: 'Fifty moves without a capture or a pawn move', insufficient_material: 'Not enough pieces to mate', agreement: 'Draw agreed',
};
const PROMOTIONS: PieceKind[] = ['q', 'r', 'b', 'n'];

export function ChessView(props: { state: ChessState }) {
  const [selected, setSelected] = createSignal<string | null>(null);
  const [promoting, setPromoting] = createSignal<{ from: string; to: string } | null>(null);
  const [flipped, setFlipped] = createSignal(false);
  let sheet: HTMLOListElement | undefined;

  const me = () => currentUser()?.id;
  const mySide = (): ChessColor | null => (props.state.white === me() ? 'white' : props.state.black === me() ? 'black' : null);
  const pieces = createMemo(() => piecesOf(props.state.fen));
  const bottom = (): ChessColor => ((mySide() === 'black') !== flipped() ? 'black' : 'white');
  const squares = createMemo(() => squaresFor(bottom()));
  const started = () => props.state.moves.length > 0;
  const running = () => !props.state.result && !!props.state.white && !!props.state.black;
  const myTurn = () => running() && mySide() === props.state.turn;
  const targets = createMemo(() => { const from = selected(); return from && myTurn() ? targetsOf(props.state.legal, from) : []; });
  const checked = () => (props.state.check ? Object.entries(pieces()).find(([, piece]) => piece.kind === 'k' && piece.color === props.state.turn)?.[0] : undefined);

  // A new position: whatever I had picked up is stale.
  createEffect(on(() => props.state.fen, () => {
    setSelected(null);
    setPromoting(null);
    queueMicrotask(() => { if (sheet) sheet.scrollTop = sheet.scrollHeight; });
  }));

  const play = (uci: string) => { setSelected(null); setPromoting(null); void sendActivity({ kind: 'chess_move', uci }); };

  function press(square: string) {
    if (!myTurn()) return;
    const from = selected();
    if (from && targets().includes(square)) {
      if (props.state.legal.includes(`${from}${square}`)) play(`${from}${square}`);
      else setPromoting({ from, to: square });
      return;
    }
    setPromoting(null);
    setSelected(from !== square && pieces()[square]?.color === mySide() ? square : null);
  }

  const label = (square: string) => {
    const piece = pieces()[square];
    return piece ? `${square}: ${t(`${piece.color} ${PIECE_NAMES[piece.kind]}`)}` : square;
  };

  const status = () => {
    const { result, turn, check, white, black } = props.state;
    if (result) return result.winner ? t('{name} won', { name: personName(props.state[result.winner] ?? '') }) : t('Draw');
    if (!white || !black) return t('Waiting for a second player');
    const move = myTurn() ? t('Your move') : t(turn === 'white' ? 'White to move' : 'Black to move');
    return check ? `${move} · ${t('Check')}` : move;
  };

  const Seat = (seat: { color: ChessColor }) => {
    const player = () => props.state[seat.color];
    return (
      <div class={`chess-seat${running() && props.state.turn === seat.color ? ' active' : ''}`}>
        <span class={`chess-side ${seat.color}`} aria-hidden="true" />
        <Show when={player()} fallback={
          <Button size="sm" variant="secondary" onClick={() => void sendActivity({ kind: 'chess_sit', color: seat.color })}>
            {t(seat.color === 'white' ? 'Play White' : 'Play Black')}
          </Button>
        }>
          {(id) => (<>
            <Avatar name={personName(id())} id={id()} size={24} />
            <span class="grow trunc fs13">{personName(id())}</span>
            <Show when={id() === me() && !started()}>
              <Button size="sm" variant="ghost" iconOnly icon="x" label={t('Stand up')} onClick={() => void sendActivity({ kind: 'chess_stand' })} />
            </Show>
          </>)}
        </Show>
      </div>
    );
  };

  return (
    <div class="chess">
      <div class="chess-board-wrap">
        <div class="chess-board" role="group" aria-label={t('Chess board')}>
          <For each={squares()}>{(square, index) => {
            const piece = () => pieces()[square];
            return (
              <button
                type="button"
                class="chess-square"
                classList={{
                  dark: isDark(square), selected: selected() === square, target: targets().includes(square), taken: targets().includes(square) && !!piece(),
                  last: !!props.state.last && (props.state.last.startsWith(square) || props.state.last.slice(2, 4) === square), check: checked() === square,
                }}
                data-square={square}
                aria-label={label(square)}
                aria-pressed={selected() === square}
                onClick={() => press(square)}
              >
                <Show when={index() % 8 === 0}><span class="chess-coord coord-rank" aria-hidden="true">{square[1]}</span></Show>
                <Show when={index() >= 56}><span class="chess-coord coord-file" aria-hidden="true">{square[0]}</span></Show>
                <Show when={piece()}>{(shown) => <span class={`chess-piece ${shown().color}`} aria-hidden="true">{GLYPHS[shown().kind]}</span>}</Show>
              </button>
            );
          }}</For>
        </div>
        <Show when={promoting()}>{(move) => (
          <div class="chess-promotion" role="group" aria-label={t('Promote the pawn to')}>
            <For each={PROMOTIONS}>{(kind) => (
              <button type="button" class="chess-square" aria-label={t(`${mySide()} ${PIECE_NAMES[kind]}`)} onClick={() => play(`${move().from}${move().to}${kind}`)}>
                <span class={`chess-piece ${mySide()}`} aria-hidden="true">{GLYPHS[kind]}</span>
              </button>
            )}</For>
          </div>
        )}</Show>
      </div>
      <div class="chess-info">
        <Seat color={bottom() === 'white' ? 'black' : 'white'} />
        <div class="chess-status" role="status">
          <strong>{status()}</strong>
          <Show when={props.state.result}>{(result) => <span class="t3 fs12">{t(ENDS[result().reason])}</span>}</Show>
        </div>
        <ol class="chess-moves" ref={sheet} aria-label={t('Moves')}>
          <For each={moveRows(props.state.moves)}>{(row) => <li><span class="t3">{row.number}.</span><span>{row.white}</span><span>{row.black}</span></li>}</For>
        </ol>
        <Seat color={bottom()} />
        <Show when={mySide() && running()}>
          <Show when={props.state.draw_offer && props.state.draw_offer !== mySide()} fallback={
            <div class="activity-actions">
              <Button size="sm" variant="secondary" disabled={!!props.state.draw_offer} onClick={() => void sendActivity({ kind: 'chess_draw' })}>{t(props.state.draw_offer ? 'Draw offered' : 'Offer a draw')}</Button>
              <Button size="sm" variant="danger-ghost" onClick={() => void sendActivity({ kind: 'chess_resign' })}>{t('Resign')}</Button>
            </div>
          }>
            <div class="col g6">
              <span class="fs13">{t('Your opponent offers a draw')}</span>
              <div class="activity-actions">
                <Button size="sm" variant="primary" onClick={() => void sendActivity({ kind: 'chess_draw' })}>{t('Accept')}</Button>
                <Button size="sm" variant="secondary" onClick={() => void sendActivity({ kind: 'chess_decline_draw' })}>{t('Decline')}</Button>
              </div>
            </div>
          </Show>
        </Show>
        <div class="activity-actions">
          <Show when={mySide() && props.state.result}>
            <Button size="sm" variant="primary" icon="refresh" onClick={() => void sendActivity({ kind: 'chess_rematch' })}>{t('Rematch')}</Button>
          </Show>
          <Button size="sm" variant="ghost" onClick={() => setFlipped(!flipped())}>{t('Flip the board')}</Button>
        </div>
      </div>
    </div>
  );
}
