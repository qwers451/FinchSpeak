// Melodies for calls, made in code like the feedback tones: birdsong for the person called and the
// steady tone the caller hears while it rings.

import { audioContext } from './tones';

/** One note: when it starts (ms), its start and end frequency (Hz), its length (ms) and its loudness (0..1). */
type Note = [at: number, from: number, to: number, ms: number, gain?: number];

interface Melody {
  notes: Note[];
  /** The melody starts again after this long. */
  periodMs: number;
}

export const RINGTONE_IDS = ['finch', 'nightingale', 'canary', 'cuckoo', 'owl', 'phone'] as const;
export type RingtoneId = (typeof RINGTONE_IDS)[number];
export const DEFAULT_RINGTONE: RingtoneId = 'finch';

/** Names of the built-in melodies (English source strings). */
export const RINGTONE_NAMES: Record<RingtoneId, string> = {
  finch: 'Chaffinch', nightingale: 'Nightingale', canary: 'Canary', cuckoo: 'Cuckoo', owl: 'Owl', phone: 'Telephone',
};

/** `count` notes, `stepMs` apart, each made from its number. */
const run = (count: number, start: number, stepMs: number, note: (i: number) => [from: number, to: number, ms: number, gain?: number]): Note[] =>
  Array.from({ length: count }, (_, i): Note => [start + i * stepMs, ...note(i)]);

export const MELODIES: Record<RingtoneId, Melody> = {
  // A chaffinch: slow notes that speed up as they fall, then a flourish.
  finch: {
    periodMs: 3000,
    notes: [
      ...run(4, 0, 140, (i) => [2700 - i * 90, 2250 - i * 80, 100, 0.8]),
      ...run(6, 560, 85, (i) => [2300 - i * 70, 1900 - i * 60, 62]),
      [1080, 1650, 2650, 130], [1220, 2650, 1850, 190],
    ],
  },
  nightingale: {
    periodMs: 3600,
    notes: [
      ...run(3, 0, 330, (i) => [1850, 1900, 270, 0.45 + i * 0.25]),
      ...run(8, 1020, 92, () => [1250, 1550, 70]),
      ...run(5, 1800, 70, (i) => [2300 + i * 60, 2700, 50, 0.8]),
    ],
  },
  canary: { periodMs: 2800, notes: run(18, 0, 72, (i) => [1800 + i * 55, 2050 + i * 55, 56, 0.6 + (i % 2) * 0.4]) },
  cuckoo: { periodMs: 3000, notes: [[0, 740, 730, 190], [280, 588, 580, 300], [1000, 740, 730, 190], [1280, 588, 580, 300]] },
  owl: { periodMs: 3800, notes: [[0, 370, 385, 320], [620, 365, 365, 130], [800, 365, 365, 130], [1000, 390, 345, 620]] },
  phone: {
    periodMs: 3000,
    notes: [...run(10, 0, 50, (i) => { const f = i % 2 ? 1050 : 850; return [f, f, 48, 0.7]; }),
      ...run(10, 650, 50, (i) => { const f = i % 2 ? 1050 : 850; return [f, f, 48, 0.7]; })],
  },
};

/** What the caller hears while the other side rings: one second on, three off. */
const RINGBACK: Melody = { periodMs: 4000, notes: [[0, 425, 425, 1000, 0.4]] };

const PEAK = 0.22;

export const isBuiltInRingtone = (id: string): id is RingtoneId => (RINGTONE_IDS as readonly string[]).includes(id);

function schedule(audio: AudioContext, out: AudioNode, melody: Melody) {
  const start = audio.currentTime + 0.03;
  for (const [at, from, to, ms, loud = 1] of melody.notes) {
    const begin = start + at / 1000;
    const end = begin + ms / 1000;
    const oscillator = audio.createOscillator();
    const gain = audio.createGain();
    oscillator.type = 'sine';
    oscillator.frequency.setValueAtTime(from, begin);
    oscillator.frequency.exponentialRampToValueAtTime(to, end);
    gain.gain.setValueAtTime(0, begin);
    gain.gain.linearRampToValueAtTime(loud * PEAK, begin + Math.min(0.02, ms / 4000));
    gain.gain.setValueAtTime(loud * PEAK, begin + (ms / 1000) * 0.6);
    gain.gain.linearRampToValueAtTime(0, end);
    oscillator.connect(gain).connect(out);
    oscillator.start(begin);
    oscillator.stop(end + 0.02);
  }
}

/** Repeats what `play` starts every `periodMs` until the returned function is called; stopping is silent at once. */
export function loopSound(volume: number, play: (audio: AudioContext, out: AudioNode) => number): () => void {
  const audio = audioContext();
  if (!audio || volume <= 0) return () => {};
  let timer: ReturnType<typeof setTimeout> | undefined;
  let out: GainNode | undefined;
  try {
    void audio.resume?.()?.catch(() => {});
    out = audio.createGain();
    out.gain.value = Math.min(1, volume);
    out.connect(audio.destination);
    const target = out;
    const again = () => {
      try { timer = setTimeout(again, play(audio, target)); } catch { /* no sound is not an error */ }
    };
    again();
  } catch { /* no sound is not an error */ }
  return () => {
    clearTimeout(timer);
    out?.disconnect();
  };
}

const loopMelody = (melody: Melody, volume: number) => loopSound(volume, (audio, out) => { schedule(audio, out, melody); return melody.periodMs; });

export const startRingtone = (id: RingtoneId, volume: number): (() => void) => loopMelody(MELODIES[id], volume);
export const startRingback = (volume: number): (() => void) => loopMelody(RINGBACK, volume);
