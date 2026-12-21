import { createSignal } from 'solid-js';
import type { User } from '../types';

// Keep identity independent of the stores that depend on it, including voice hotkeys.
export const [currentUser, setCurrentUser] = createSignal<User | null>(null);
export const [nativeSessionGeneration, setNativeSessionGeneration] = createSignal<number | null>(null);
let sessionGeneration = 0;
export function currentSessionGeneration() {
  return sessionGeneration;
}

export function invalidateSession() {
  sessionGeneration++;
  setNativeSessionGeneration(null);
}

/** Capture before awaiting work. A profile edit can replace the user object without changing its owner. */
export function sessionGuard() {
  const owner = currentUser()?.id;
  const generation = currentSessionGeneration();
  const native = nativeSessionGeneration();
  // The initial authenticated event can arrive while sign-in is loading channels.
  return () => generation === currentSessionGeneration() && owner === currentUser()?.id
    && (native === null || native === nativeSessionGeneration());
}
