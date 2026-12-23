import { render } from 'solid-js/web';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { api } from '../../services/api';
import { t } from '../../i18n';
import { activity } from '../../qa/fixtures';
import { setCurrentUser } from '../../stores/authStore';
import { applyRoomActivity, resetRoomActivity, roomActivity, setActivityPanelOpen } from '../../stores/roomActivityStore';
import { sessionHandlers, setKnownUsers, setServerFeatures } from '../../stores/sessionStore';
import { setActiveVoiceChannel } from '../../stores/voiceStore';
import { toasts } from '../../ui/toastStore';
import type { RoomActivityState } from '../../types';
import { ActivityWindow } from './ActivityWindow';
import { clockText } from './ChessClock';
import { planMotion } from './chessMotion';
import { movePaths, moveRows, piecesOf, squaresFor, targetsOf } from './chessBoard';
import { restingAngle } from './WheelView';

const room = { id: 'v-1', short_id: 1, name: 'Room', channel_type: 'voice' as const, position: 0, bitrate_kbps: 64 };
const me = { id: 'u-00', username: 'me', display_name: 'Me', role: 'member' as const, status: 'online' as const };
const rival = { ...me, id: 'u-07', username: 'rival', display_name: 'Rival' };
let dispose: (() => void) | undefined;

const show = (state: RoomActivityState | null) => applyRoomActivity({ channel_id: 'v-1', state, server_ms: Date.now() });
const button = (label: string) => [...document.querySelectorAll('button')].find((item) => item.textContent?.trim() === label);
const square = (name: string) => document.querySelector<HTMLButtonElement>(`[data-square="${name}"]`)!;

beforeEach(() => {
  setCurrentUser(me);
  setKnownUsers([me, rival]);
  setServerFeatures(['room-activities']);
  setActiveVoiceChannel(room);
  vi.spyOn(api, 'roomActivity').mockResolvedValue();
  const root = document.createElement('div');
  document.body.append(root);
  dispose = render(() => <ActivityWindow />, root);
  show(null);
  setActivityPanelOpen(true);
});

afterEach(() => {
  dispose?.();
  resetRoomActivity();
  setActiveVoiceChannel(null);
  document.body.innerHTML = '';
  vi.restoreAllMocks();
});

it('reads a position and the moves of a piece', () => {
  const pieces = piecesOf('rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq - 0 1');
  expect(pieces.e4).toEqual({ kind: 'p', color: 'white' });
  expect(pieces.e8).toEqual({ kind: 'k', color: 'black' });
  expect(Object.keys(pieces)).toHaveLength(32);
  expect([squaresFor('white')[0], squaresFor('black')[0]]).toEqual(['a8', 'h1']);
  expect(targetsOf(['b7a8q', 'b7a8n', 'b7b8q', 'a2a3'], 'b7')).toEqual(['a8', 'b8']);
  expect(moveRows(['e4', 'e5', 'Nf3'])).toEqual([{ number: 1, white: 'e4', black: 'e5' }, { number: 2, white: 'Nf3', black: undefined }]);
});

it('keeps clocks readable near zero and only ticks for the active player', () => {
  expect([0, 1, 9900, 10000, 60000, 901000].map(clockText)).toEqual(['0:00.0', '0:00.1', '0:09.9', '0:10', '1:00', '15:01']);
  vi.useFakeTimers();
  try {
    const state = activity('chess')!;
    if (state.activity.kind !== 'chess') throw new Error('Missing fixture');
    const clock = { ...state.activity.clock!, deadline_ms: Date.now() + 10100 };
    show({ ...state, activity: { ...state.activity, clock } });
    const time = (side: string) => document.querySelector(`.chess-clock[data-side="${side}"]`)!;
    expect(time('white').textContent).toBe('0:11');
    expect(time('black').textContent).toBe('2:07');
    expect(document.querySelector('.chess-presets')).toBeNull();
    vi.advanceTimersByTime(400);
    expect(time('white').textContent).toBe('0:09.7');
    expect(time('white').classList.contains('urgent')).toBe(true);
    vi.advanceTimersByTime(12000);
    expect(time('white').textContent).toBe('0:00.0');
    expect(time('black').textContent).toBe('2:07');
    show({ ...state, activity: { ...state.activity, clock: { ...clock, flagged: 'white', deadline_ms: null, white_ms: 0 },
      result: { winner: 'black', reason: 'resignation' }, legal: [] } });
    expect(document.querySelector('.chess-status')?.textContent).toContain(t('Time expired'));
  } finally {
    vi.useRealTimers();
  }
});

it('lets the seated player choose the time before the opponent joins', () => {
  const state = activity('chess')!;
  if (state.activity.kind !== 'chess') throw new Error('Missing fixture');
  const lobby = { ...state.activity, moves: [], black: null, legal: [], clock: { ...state.activity.clock!, deadline_ms: null } };
  show({ ...state, activity: lobby });
  expect(document.querySelectorAll('.chess-presets button')).toHaveLength(8);
  expect(document.querySelector('.chess-presets [aria-pressed="true"]')?.textContent).toBe('3+2');
  button('5+3')!.click();
  expect(api.roomActivity).toHaveBeenCalledWith({ kind: 'chess_time', base_seconds: 300, increment_seconds: 3 });
  show({ ...state, activity: { ...lobby, clock: undefined } });
  expect(document.querySelector('.chess-time')).toBeNull();
});

it('skips arcade effects when reduced motion is requested', async () => {
  const state = activity('chess')!;
  if (state.activity.kind !== 'chess') throw new Error('Missing fixture');
  const root = document.documentElement;
  const previous = root.dataset.reduceMotion;
  root.dataset.reduceMotion = 'true';
  try {
    show(state);
    show({ ...state, activity: { ...state.activity, last: 'f3e5', moves: [...state.activity.moves, 'Nxe5'],
      fen: state.activity.fen.replace('/4p3/', '/4N3/').replace('/5N2/', '/8/') } });
    await Promise.resolve();
    expect(document.querySelector('.chess-fx')).toBeNull();
    expect(square('e5').querySelector('svg.white')).toBeTruthy();
  } finally {
    if (previous == null) delete root.dataset.reduceMotion;
    else root.dataset.reduceMotion = previous;
  }
});

it('starts the game that was picked', () => {
  document.querySelector<HTMLButtonElement>('.activity-choice')!.click();
  expect(api.roomActivity).toHaveBeenCalledWith({ kind: 'start', activity: 'chess' });
});

it('plans both pieces on castling and one on promotion', () => {
  expect(movePaths('8/8/8/8/8/8/8/4K2R', 'e1g1')).toEqual([{ from: 'e1', to: 'g1' }, { from: 'h1', to: 'f1' }]);
  expect(movePaths('8/1P6/8/8/8/8/8/8', 'b7b8q')).toEqual([{ from: 'b7', to: 'b8' }]);
});

it('tracks the real capture square, promotions and the second castling piece', () => {
  const ep = planMotion('8/8/8/3pP3/8/8/8/8', '8/8/3P4/8/8/8/8/8', 'e5d6');
  expect(ep?.captured?.square).toBe('d5');
  expect(ep?.landing).toBe('d6');
  const crown = planMotion('r7/1P6/8/8/8/8/8/8', 'N7/8/8/8/8/8/8/8', 'b7a8n');
  expect(crown?.promotion).toEqual({ kind: 'p', color: 'white' });
  expect(crown?.captured?.piece.kind).toBe('r');
  expect(crown?.jump).toBe(false);
  expect(planMotion('8/8/8/8/8/8/8/4K2R', '8/8/8/8/8/8/8/5RK1', 'e1g1')?.paths[1])
    .toEqual({ from: 'h1', to: 'f1' });
});

it('uses original vector pieces and saves a personal board color', () => {
  localStorage.removeItem('finchspeak.chess.board');
  show(activity('chess'));
  expect(square('f3').querySelector('svg.chess-piece')).toBeTruthy();
  expect(document.querySelector('.chess')?.getAttribute('data-board')).toBe('Meadow');
  document.querySelector<HTMLButtonElement>('button[data-board="Lagoon"]')!.click();
  expect(document.querySelector('.chess')?.getAttribute('data-board')).toBe('Lagoon');
  expect(localStorage.getItem('finchspeak.chess.board')).toBe('Lagoon');
  localStorage.removeItem('finchspeak.chess.board');
});

it('animates a server-confirmed move, never the initial position', async () => {
  const animate = vi.fn();
  const prior = Object.getOwnPropertyDescriptor(Element.prototype, 'animate');
  Object.defineProperty(Element.prototype, 'animate', { configurable: true, value: animate });
  try {
    const state = activity('chess')!;
    show(state);
    await Promise.resolve();
    expect(animate).not.toHaveBeenCalled();
    if (state.activity.kind !== 'chess') throw new Error('Missing fixture');
    const next = { ...state.activity, last: 'f3e5', moves: [...state.activity.moves, 'Nxe5'],
      fen: state.activity.fen.replace('/4p3/', '/4N3/').replace('/5N2/', '/8/') };
    show({ ...state, activity: next });
    await Promise.resolve();
    expect(animate.mock.instances).toContain(square('e5').querySelector('svg'));
    expect(document.querySelector('.chess-capture svg.black')).toBeTruthy();
    expect(document.querySelectorAll('.chess-hit i')).toHaveLength(6);
    expect(animate.mock.instances).toContain(square('e5').querySelector('svg g'));
    expect(animate.mock.calls[1][0][1].transform).toContain('translateY(-39%)');
    button(t('Flip the board'))!.click();
    expect(document.querySelector('.chess-fx')).toBeNull();
  } finally {
    if (prior) Object.defineProperty(Element.prototype, 'animate', prior);
    else Reflect.deleteProperty(Element.prototype, 'animate');
  }
});

it('moves a piece by two clicks and only to legal squares', () => {
  show(activity('chess'));
  square('f3').click();
  expect(square('e5').classList.contains('target')).toBe(true);
  square('a5').click();
  expect(api.roomActivity).not.toHaveBeenCalled();
  square('f3').click();
  square('e5').click();
  expect(api.roomActivity).toHaveBeenCalledWith({ kind: 'chess_move', uci: 'f3e5' });
});

it('asks what a pawn turns into', () => {
  show(activity('chess'));
  square('b7').click();
  square('a8').click();
  expect(api.roomActivity).not.toHaveBeenCalled();
  document.querySelectorAll<HTMLButtonElement>('.chess-promotion button')[3].click();
  expect(api.roomActivity).toHaveBeenCalledWith({ kind: 'chess_move', uci: 'b7a8n' });
});

it('spectators cannot move, and Black sees the board from their side', () => {
  setCurrentUser({ ...me, id: 'u-05' });
  show(activity('chess'));
  square('f3').click();
  expect(square('f3').classList.contains('selected')).toBe(false);
  setCurrentUser(rival);
  expect(document.querySelector('.chess-square')?.getAttribute('data-square')).toBe('h1');
});

it('the pointer rests on the middle of the winning segment', () => {
  expect(restingAngle(0, 4)).toBe(315);
  expect(restingAngle(3, 4)).toBe(45);
});

it('hides the winner of the wheel until it stops', () => {
  vi.useFakeTimers();
  try {
    const state = activity('wheel-end')!;
    if (state.activity.kind !== 'wheel') throw new Error('not a wheel');
    const spin = { ...state.activity.spin!, at_server_ms: Date.now() };
    show({ ...state, activity: { ...state.activity, spin } });
    const result = () => document.querySelector('.wheel-result')?.textContent;
    expect(result()).toBe(t('The wheel is turning…'));
    expect(button(t('Spin'))?.disabled).toBe(true);
    vi.advanceTimersByTime(spin.duration_ms + 50);
    expect(result()).toBe(state.activity.options[2]);
  } finally { vi.useRealTimers(); }
});

it('adds several wheel options at once', () => {
  show(activity('wheel'));
  const input = document.querySelector<HTMLInputElement>('.wheel-side input')!;
  input.value = 'a, b';
  input.dispatchEvent(new InputEvent('input', { bubbles: true }));
  input.form!.dispatchEvent(new SubmitEvent('submit', { bubbles: true, cancelable: true }));
  const command = vi.mocked(api.roomActivity).mock.calls[0][0];
  expect(command.kind === 'wheel_set' && command.options.slice(-2)).toEqual(['a', 'b']);
});

it('takes one answer per melody round and shows the right one', () => {
  show(activity('melody'));
  const options = () => [...document.querySelectorAll<HTMLButtonElement>('.melody-option')];
  options()[0].click();
  expect(api.roomActivity).toHaveBeenCalledWith({ kind: 'melody_answer', round: 2, option: 0 });
  expect(options().every((option) => option.disabled)).toBe(true);
  show(activity('melody-reveal'));
  expect(options()[1].classList.contains('right')).toBe(true);
  expect(options()[0].classList.contains('wrong')).toBe(true);
});

it('announces an activity someone else starts, but not the one found on joining', () => {
  setActivityPanelOpen(false);
  const count = () => toasts().filter((toast) => toast.title.includes(t('Chess'))).length;
  resetRoomActivity();
  const before = count();
  sessionHandlers['room-activity']({ channel_id: 'v-1', state: activity('chess'), server_ms: Date.now() });
  expect(count()).toBe(before);
  show(null);
  show({ ...activity('chess')!, activity_id: 'a-2' });
  expect(count()).toBe(before + 1);
});

it('belongs to the room it was sent for', () => {
  show(activity('chess'));
  expect(roomActivity()).not.toBeNull();
  setActiveVoiceChannel({ ...room, id: 'v-2' });
  expect(roomActivity()).toBeNull();
});
