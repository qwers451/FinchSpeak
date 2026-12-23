export type Persona = { style: number; grammar: number; length: number; wit: number; note: string };
export type Turn = { question: string; answer?: string | null };
export type Step = { author: string; reader: string; round: number; text: string; other?: string; bot: boolean; correct: boolean | null };
export type Score = { points: number; correct: number; fooled: number; votes: number; streak: number };
export type DoubleView = {
  phase: 'lobby' | 'seed' | 'write' | 'pick' | 'interview' | 'finished';
  round: number; rounds: number; deadline: number; interview: boolean;
  players: { id: string; score: Score | null }[];
  persona?: Persona; preview?: string | null;
  sent?: boolean; prompt?: string; options?: string[]; pick?: number | null;
  turns?: Turn[]; incoming?: Turn[]; guess?: boolean | null; failed?: boolean;
  stories?: { author: string; seed: string; steps: Step[] }[]; vote?: number[] | null;
  chats?: { round: number; author: string; turns: Turn[]; bot: boolean; correct: boolean | null; failed: boolean }[];
  failures?: number;
};
export type Send = (kind: string, fields?: Record<string, unknown>) => void;
