import { createEffect, createRoot, createSignal } from 'solid-js';
import { BULLFINCH_COLORS, DEFAULT_THEME_COLORS, isLightTheme, parseThemeColors, THEME_VARIABLE_NAMES, themeVariables, type ThemeColors } from './themeColors';
import { canRevealTheme, revealTheme } from '../ui/motion';

// Settings that live on this computer only: notifications, looks.

/** Which synthesised set the feedback tones use: birds (chirps) or soft (the first, gentler tones). */
export type SoundSet = 'birds' | 'soft';

export interface NotificationPrefs {
  /** Tell me when I am mentioned (also when the window is in the background). */
  mentions: boolean;
  /** Tell me about every message in channels I am not looking at. */
  allMessages: boolean;
  /** Tell me when someone joins the voice room I am in. */
  voiceJoin: boolean;
  /** Tell me when someone answers one of my messages. */
  replies: boolean;
  /** Tell me when someone calls me to a voice room ("Позвать за собой" or "Позвать сюда"). */
  flockCalls: boolean;
  /** Tell me when someone starts sharing a screen in the voice room I am in. */
  screenShares: boolean;
  sounds: boolean;
  /** Feedback tones for my own voice actions: joining and leaving, mute and deafen, push-to-talk. */
  voiceSounds: boolean;
  /** 0..1 */
  soundVolume: number;
  /** The tone set for every feedback sound, and for the default join sound when someone has none of their own. */
  soundSet: SoundSet;
  /** The melody other people hear when I ring them: a built-in one or `sound:<soundboard id>`. */
  ringtone: string;
  /** Hear a melody when someone rings me, and the tone while I ring someone. */
  ringSounds: boolean;
  /** Flash the taskbar button while the window is in the background. */
  flash: boolean;
}

export interface AppearancePrefs {
  /** `user` paints the interface with `customColors`; `bullfinch` with the logo colours. */
  theme: 'bullfinch' | 'claude' | 'custom' | 'user' | 'winter';
  snow: boolean;
  /** Set once the Bullfinch theme became the default for this person; saved prefs without it switch over once. */
  brandTheme161: boolean;
  /** Set once Claude Dark became the default again (1.7); saved prefs without it move Bullfinch to Claude Dark once. */
  claudeDefault17: boolean;
  customColors: ThemeColors;
  language: 'ru' | 'en';
  density: 'comfortable' | 'compact';
  textSize: 'small' | 'medium' | 'large';
  reduceMotion: boolean;
  speakingStyle: 'pulse' | 'ring' | 'waves' | 'bars' | 'glow';
  showMembers: boolean;
}

export interface OverlayPrefs {
  /** Off hides the mini window everywhere: the dock button, the tray item, the hotkey and the game rule. */
  enabled: boolean;
  /** 0.3..1: how solid the mini window looks. */
  opacity: number;
  /** Show the mini window by itself while my game is running. */
  autoInGame: boolean;
  /** Mouse clicks pass through the mini window to what is below it. */
  clickThrough: boolean;
}

export interface Prefs {
  privacy: { shareActivity: boolean; trackGames: boolean };
  notifications: NotificationPrefs;
  appearance: AppearancePrefs;
  overlay: OverlayPrefs;
  /** Channel id -> muted until (ms since 1970; Infinity as null = until turned back on). */
  mutedChannels: Record<string, number | null>;
}

export const DEFAULT_PREFS: Prefs = {
  privacy: { shareActivity: true, trackGames: false },
  overlay: { enabled: true, opacity: 0.85, autoInGame: false, clickThrough: false },
  notifications: { mentions: true, allMessages: false, voiceJoin: true, replies: true, flockCalls: true, screenShares: true, sounds: true, voiceSounds: true, soundVolume: 0.6, soundSet: 'birds', ringtone: 'finch', ringSounds: true, flash: true },
  appearance: { theme: 'claude', snow: true, brandTheme161: true, claudeDefault17: true, customColors: DEFAULT_THEME_COLORS, language: 'ru', density: 'comfortable', textSize: 'medium', reduceMotion: false, speakingStyle: 'pulse', showMembers: true },
  mutedChannels: {},
};

const KEY = 'finchspeak.prefs';

/** Scale for each text size, applied as the zoom of the whole interface. */
export const TEXT_ZOOM: Record<AppearancePrefs['textSize'], number> = { small: 0.92, medium: 1, large: 1.12 };

const bool = (value: unknown, fallback: boolean) => (typeof value === 'boolean' ? value : fallback);
const pick = <T extends string>(value: unknown, allowed: readonly T[], fallback: T): T => (allowed.includes(value as T) ? (value as T) : fallback);

const THEMES = ['bullfinch', 'claude', 'custom', 'user', 'winter'] as const;

/** The saved theme, or the one-time 1.7 switch from the Bullfinch default of 1.6 to Claude Dark. */
function resolveTheme(a: Record<string, unknown>): AppearancePrefs['theme'] {
  const d = DEFAULT_PREFS.appearance.theme;
  if (a.claudeDefault17 === true) return pick(a.theme, THEMES, d);
  if (a.brandTheme161 === true) {
    const saved = pick(a.theme, THEMES, d);
    return saved === 'bullfinch' ? 'claude' : saved;
  }
  return d;
}

/** Read what was saved, repairing anything that is missing or of the wrong type. */
export function parsePrefs(raw: string | null): Prefs {
  let saved: Partial<Record<keyof Prefs, Record<string, unknown>>> = {};
  try {
    const parsed = JSON.parse(raw ?? '{}');
    if (parsed && typeof parsed === 'object') saved = parsed;
  } catch { /* corrupt: start from the defaults */ }
  const n = saved.notifications ?? {};
  const a = saved.appearance ?? {};
  const d = DEFAULT_PREFS;
  const volume = typeof n.soundVolume === 'number' && Number.isFinite(n.soundVolume) ? Math.min(1, Math.max(0, n.soundVolume)) : d.notifications.soundVolume;
  const o = saved.overlay ?? {};
  const opacity = typeof o.opacity === 'number' && Number.isFinite(o.opacity) ? Math.min(1, Math.max(0.3, o.opacity)) : d.overlay.opacity;
  const muted: Record<string, number | null> = {};
  for (const [id, until] of Object.entries(saved.mutedChannels ?? {})) {
    if (until === null || (typeof until === 'number' && Number.isFinite(until))) muted[id] = until as number | null;
  }
  return {
    privacy: { trackGames: saved.privacy?.trackGames === true, shareActivity: bool(saved.privacy?.shareActivity, d.privacy.shareActivity) },
    notifications: {
      mentions: bool(n.mentions, d.notifications.mentions),
      allMessages: bool(n.allMessages, d.notifications.allMessages),
      voiceJoin: bool(n.voiceJoin, d.notifications.voiceJoin),
      replies: bool(n.replies, d.notifications.replies),
      flockCalls: bool(n.flockCalls, d.notifications.flockCalls),
      screenShares: bool(n.screenShares, d.notifications.screenShares),
      sounds: bool(n.sounds, d.notifications.sounds),
      voiceSounds: bool(n.voiceSounds, d.notifications.voiceSounds),
      soundVolume: volume,
      ringtone: typeof n.ringtone === 'string' && /^[\w:-]{1,64}$/.test(n.ringtone) ? n.ringtone : d.notifications.ringtone,
      ringSounds: bool(n.ringSounds, d.notifications.ringSounds),
      soundSet: pick(n.soundSet, ['birds', 'soft'] as const, d.notifications.soundSet),
      flash: bool(n.flash, d.notifications.flash),
    },
    overlay: { enabled: bool(o.enabled, d.overlay.enabled), opacity, autoInGame: bool(o.autoInGame, d.overlay.autoInGame), clickThrough: bool(o.clickThrough, d.overlay.clickThrough) },
    appearance: {
      // Claude Dark is the default again (1.7). Prefs saved while Bullfinch was the default (1.6) switch over once:
      // a Bullfinch choice becomes Claude Dark, any other theme is kept. A later choice is always kept.
      theme: resolveTheme(a),
      snow: bool(a.snow, true),
      brandTheme161: true,
      claudeDefault17: true,
      customColors: parseThemeColors(a.customColors),
      language: pick(a.language, ['ru', 'en'] as const, d.appearance.language),
      density: pick(a.density, ['comfortable', 'compact'] as const, d.appearance.density),
      textSize: pick(a.textSize, ['small', 'medium', 'large'] as const, d.appearance.textSize),
      reduceMotion: bool(a.reduceMotion, d.appearance.reduceMotion),
      speakingStyle: pick(a.speakingStyle, ['pulse', 'ring', 'waves', 'bars', 'glow'], d.appearance.speakingStyle),
      showMembers: bool(a.showMembers, d.appearance.showMembers),
    },
    mutedChannels: muted,
  };
}

function load(): Prefs {
  try {
    return parsePrefs(localStorage.getItem(KEY));
  } catch {
    return DEFAULT_PREFS;
  }
}

export const [prefs, setPrefs] = createSignal<Prefs>(load());

export function updatePrivacy(change: Partial<Prefs['privacy']>) {
  setPrefs((previous) => ({ ...previous, privacy: { ...previous.privacy, ...change } }));
}

export function updateNotifications(change: Partial<NotificationPrefs>) {
  setPrefs((previous) => ({ ...previous, notifications: { ...previous.notifications, ...change } }));
}

export function updateAppearance(change: Partial<AppearancePrefs>) {
  setPrefs((previous) => ({ ...previous, appearance: { ...previous.appearance, ...change } }));
}

export function updateOverlay(change: Partial<OverlayPrefs>) {
  setPrefs((previous) => ({ ...previous, overlay: { ...previous.overlay, ...change } }));
}

/** Mute a channel for `ms` milliseconds, or until turned back on when `ms` is null. */
export function muteChannel(channelId: string, ms: number | null, now = Date.now()) {
  setPrefs((previous) => ({ ...previous, mutedChannels: { ...previous.mutedChannels, [channelId]: ms === null ? null : now + ms } }));
}

export function unmuteChannel(channelId: string) {
  setPrefs((previous) => {
    const { [channelId]: _gone, ...rest } = previous.mutedChannels;
    return { ...previous, mutedChannels: rest };
  });
}

export function isChannelMuted(channelId: string, now = Date.now()): boolean {
  const entry = prefs().mutedChannels;
  if (!(channelId in entry)) return false;
  const until = entry[channelId];
  return until === null || until > now;
}

/** How long colors take to blend into a newly chosen theme. */
export const THEME_BLEND_MS = 420;
let blendTimer: ReturnType<typeof setTimeout> | undefined;
let paintedColors: string | null = null;

/** Let every color blend into the new theme for a moment instead of jumping. */
function blendColors(root: HTMLElement, appearance: AppearancePrefs) {
  const reduced = appearance.reduceMotion || (typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches);
  if (reduced) return;
  root.dataset.themeBlend = 'true';
  clearTimeout(blendTimer);
  blendTimer = setTimeout(() => { delete root.dataset.themeBlend; }, THEME_BLEND_MS);
}

/** Put the looks on the page (called when they change). */
export function applyAppearance(appearance: AppearancePrefs, root: HTMLElement = document.documentElement) {
  const palette = appearance.theme === 'bullfinch' ? BULLFINCH_COLORS : appearance.customColors;
  const painted = appearance.theme === 'user' || appearance.theme === 'bullfinch';
  const colors = painted ? JSON.stringify(palette) : null;
  const firstPaint = !root.dataset.theme;
  const changed = root.dataset.theme !== appearance.theme || colors !== paintedColors;
  const switched = root.dataset.theme !== appearance.theme;
  paintedColors = colors;
  const paint = () => {
    if (painted) {
      for (const [name, value] of Object.entries(themeVariables(palette))) root.style.setProperty(name, value);
      root.style.colorScheme = isLightTheme(palette) ? 'light' : 'dark';
    } else {
      for (const name of THEME_VARIABLE_NAMES) root.style.removeProperty(name);
      root.style.removeProperty('color-scheme');
    }
    root.dataset.theme = appearance.theme;
    root.lang = appearance.language;
    root.dataset.density = appearance.density;
    root.dataset.reduceMotion = String(appearance.reduceMotion);
    root.dataset.speakingStyle = appearance.speakingStyle;
    root.style.setProperty('--zoom', String(TEXT_ZOOM[appearance.textSize]));
  };
  // Switching the theme opens the new one as a circle from the click point; other changes blend colors.
  if (changed && !firstPaint && switched && canRevealTheme(appearance.reduceMotion)) revealTheme(paint, appearance.reduceMotion);
  else {
    if (changed && !firstPaint) blendColors(root, appearance);
    paint();
  }
}

// Remember changes and apply the looks, for the life of the app.
if (typeof document !== 'undefined') {
  createRoot(() => {
    createEffect(() => {
      const current = prefs();
      applyAppearance(current.appearance);
      try { localStorage.setItem(KEY, JSON.stringify(current)); } catch { /* not remembered */ }
    });
  });
}
