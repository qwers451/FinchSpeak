import type { Channel, ChessState, MelodyState, Message, RoomActivityState, MusicQueueEntry, MusicTrack, SoundInfo, User, VoiceParticipant } from '../types';

// Fixture data for the visual audit (dev only). Long names are on purpose: they are what overflows.

const LONG = 'Очень-длинное-название-канала-для-проверки-усечения-текста';
export const ME = 'u-00';

const NAMES = [
  'Михаил Заметаев', 'Anastasia-Konstantinopolskaya-Wolfeschlegelstein', 'Ян', 'Екатерина Великолепная-Прекрасная', 'Bob',
  'Дмитрий Сергеевич Нехорошев', 'Zoë', 'Всеволод Иванович Мирошниченко-Задунайский', 'Al', 'Людмила Петровна', 'Игорь', 'Кристофер Робин',
];

export const users: User[] = NAMES.map((name, i) => ({
  id: `u-${String(i).padStart(2, '0')}`,
  username: name.split(' ')[0].toLowerCase().slice(0, 18),
  display_name: name,
  role: i === 0 ? 'admin' : i === 1 ? 'moderator' : 'member',
  status: i % 4 === 3 ? 'offline' : 'online',
}));

export const channels: Channel[] = [
  { id: 'c-1', short_id: 1, name: 'общий', channel_type: 'text', position: 0, topic: 'Тема канала, которая достаточно длинная, чтобы не поместиться в строку заголовка окна', bitrate_kbps: 0 },
  { id: 'c-2', short_id: 2, name: LONG, channel_type: 'text', position: 1, bitrate_kbps: 0 },
  { id: 'c-3', short_id: 3, name: 'новости', channel_type: 'text', position: 2, bitrate_kbps: 0 },
  { id: 'v-1', short_id: 4, name: 'Голосовая комната', channel_type: 'voice', position: 3, bitrate_kbps: 64 },
  { id: 'v-2', short_id: 5, name: 'Очень длинная голосовая комната для совещаний и прочих долгих разговоров', channel_type: 'voice', position: 4, bitrate_kbps: 64 },
  { id: 'v-3', short_id: 6, name: 'Тихая', channel_type: 'voice', position: 5, bitrate_kbps: 64 },
];

const longText = 'Это очень длинное сообщение без пробелов: ' + 'абвгдеёжзийклмнопрстуфхцчшщъыьэюя'.repeat(6) + ' и ещё обычный текст, который переносится по словам как положено, чтобы проверить, что строки не вылезают за края пузыря.';
const url = 'https://example.com/a/very/long/path/that/goes/on/and/on/and/on/and/on/and/on/and/on/and/on/and/on/file.html?query=' + 'x'.repeat(80);

export function messages(): Message[] {
  const base = Date.now() - 3600_000;
  const m = (i: number, author: number, content: string, extra: Partial<Message> = {}): Message => ({
    id: `m-${i}`, channel_id: 'c-1', author_id: users[author].id, author_name: users[author].display_name, content,
    attachments: [], timestamp: base + i * 60_000, ...extra,
  });
  return [
    m(1, 1, 'Привет всем!'),
    m(2, 7, longText),
    m(3, 3, url),
    m(4, 0, 'Ответ на длинное сообщение', { reply_to: { message_id: 'm-2', author_name: users[7].display_name, snippet: longText.slice(0, 200), author_id: users[7].id } }),
    m(5, 2, 'Вложения', { attachments: [
      { id: 'a1', filename: 'очень-длинное-имя-файла-с-отчётом-за-прошлый-квартал-финальная-версия-v12-исправленная.pdf', size_bytes: 2_400_000, content_type: 'application/pdf', url: 'about:blank' },
      { id: 'a2', filename: 'notes.txt', size_bytes: 1200, content_type: 'text/plain', url: 'about:blank' },
    ] }),
    m(6, 4, 'Реакции', { reactions: [
      { emoji: '👍', user_ids: users.slice(0, 5).map((u) => u.id) }, { emoji: '🎉', user_ids: ['u-01'] }, { emoji: '❤️', user_ids: ['u-02', 'u-03'] },
      { emoji: '😂', user_ids: ['u-02'] }, { emoji: '🔥', user_ids: ['u-02'] }, { emoji: '👀', user_ids: ['u-02'] }, { emoji: '🙏', user_ids: ['u-02'] }, { emoji: '✅', user_ids: ['u-02'] },
    ] }),
    m(7, 0, 'Мой ответ, отредактированный', { edited_at: base + 8 * 60_000 }),
    m(8, 5, 'Не отправлено', { state: 'failed', failure: 'Сервер недоступен, попробуйте ещё раз через несколько секунд или проверьте подключение' }),
    ...Array.from({ length: 30 }, (_, i) => m(10 + i, i % 6, `Сообщение номер ${i + 1}`)),
  ];
}

export function participants(count: number, room = 'v-1'): VoiceParticipant[] {
  return users.slice(0, count).map((u, i) => ({
    user_id: u.id, peer_id: i + 1, username: u.display_name, channel_id: room,
    is_muted: i % 3 === 1, is_deafened: i % 5 === 4, is_speaking: i === 2, is_sharing: i === 3, server_muted: false,
  }));
}

const track = (i: number, title: string, artist: string | null = 'Исполнитель'): MusicTrack => ({
  id: `t-${i}`, uploader_id: users[i % 3].id, title, artist, duration_ms: 90_000 + i * 17_000, size_bytes: 4_000_000, format: 'mp3', temporary: false, created_at: Date.now() - i * 1000,
});
const LONG_TITLE = 'Симфония номер девять ре минор, опус 125, финал: «Ода к радости» в исполнении оркестра и хора — запись 1963 года (ремастер)';

export function library(count: number): MusicTrack[] {
  return Array.from({ length: count }, (_, i) => track(i, i % 4 === 0 ? LONG_TITLE : `Трек ${i + 1}`, i % 3 === 0 ? null : 'Группа с очень-длинным-названием-коллектива-для-проверки'));
}

export const queueEntries = (count: number): MusicQueueEntry[] => Array.from({ length: count }, (_, i) => ({
  entry_id: `e-${i}`, added_by: users[i % 4].id, track: track(i, i === 0 ? LONG_TITLE : `Трек в очереди ${i + 1}`),
}));

export const sounds: SoundInfo[] = Array.from({ length: 24 }, (_, i) => ({
  id: `s-${i}`, name: i % 5 === 0 ? 'Очень длинное название звука для проверки' : `Звук ${i + 1}`, emoji: i % 2 ? '🔔' : null, uploader_id: users[i % 3].id, duration_ms: 2000,
}));

const chess: ChessState = {
  white: 'u-00', black: 'u-07', fen: 'r1bqkbnr/pPpp1ppp/2n5/4p3/2B1P3/5N2/P1PP1PPP/RNBQK2R w KQkq - 0 5', turn: 'white', check: false,
  legal: ['b7a8q', 'b7a8r', 'b7a8b', 'b7a8n', 'b7b8q', 'f3e5', 'f3g5', 'f3d4', 'f3h4', 'f3g1', 'c4f7', 'c4b5', 'c4d5', 'e1g1', 'd2d4'],
  moves: ['e4', 'e5', 'Nf3', 'Nc6', 'Bc4', 'b5', 'Bxb5', 'Nf6'], last: 'b8c6', draw_offer: null, result: null,
};
const melody: MelodyState = {
  phase: 'playing', round: 2, rounds: 5, options: [LONG_TITLE, 'Группа — Трек 2', 'Исполнитель — Трек 3', 'Трек 4'], correct: null, ends_at_server_ms: Date.now() + 14_000, phase_ms: 20_000,
  scores: [{ user_id: 'u-07', points: 187, answered: true, option: null }, { user_id: 'u-00', points: 100, answered: false, option: null }, { user_id: 'u-02', points: 0, answered: false, option: null }],
};

/** `picker`, `chess`, `chess-end`, `wheel`, `wheel-24`, `wheel-spin`, `wheel-end`, `melody`, `melody-reveal` or `melody-lobby`. */
export function activity(name: string): RoomActivityState | null {
  const wrap = (state: RoomActivityState['activity']): RoomActivityState => ({ activity_id: 'a-1', started_by: 'u-01', activity: state });
  const options = ['Пицца', 'Суши', 'Очень длинный вариант для проверки', 'Шаурма', 'Борщ'];
  switch (name) {
    case 'double': return wrap({ kind: 'double', view: {
      phase:'lobby', round:0, rounds:5, deadline:0, interview:false,
      players:['u-01','u-02','u-07'].map(id => ({ id,score:null })),
    } });
    case 'chess': return wrap({ kind: 'chess', ...chess, clock: {
      base_seconds: 180, increment_seconds: 2, white_ms: 154000, black_ms: 127000,
      deadline_ms: Date.now() + 154000, flagged: null, rematch: null,
    } });
    case 'chess-end': return wrap({ kind: 'chess', ...chess, white: 'u-07', black: 'u-00', legal: [], result: { winner: 'white', reason: 'checkmate' } });
    case 'wheel': return wrap({ kind: 'wheel', options, spin: null });
    case 'wheel-24': return wrap({ kind: 'wheel', options: Array.from({ length: 24 }, (_, i) => `Вариант номер ${i + 1}`), spin: null });
    case 'wheel-spin': return wrap({ kind: 'wheel', options, spin: { spin_id: 's', index: 0, by: 'u-00', at_server_ms: Date.now(), duration_ms: 5000 } });
    case 'wheel-end': return wrap({ kind: 'wheel', options, spin: { spin_id: 's', index: 2, by: 'u-00', at_server_ms: Date.now() - 10_000, duration_ms: 5000 } });
    case 'melody': return wrap({ kind: 'melody', ...melody });
    case 'melody-reveal': return wrap({ kind: 'melody', ...melody, phase: 'reveal', correct: 1, scores: melody.scores.map((score, i) => ({ ...score, option: [1, 0, null][i] })) });
    case 'melody-lobby': return wrap({ kind: 'melody', ...melody, phase: 'lobby', round: 0, options: [], scores: [] });
    default: return null;
  }
}
