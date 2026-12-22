import { createSignal } from 'solid-js';
import { sessionGuard } from './sessionOwner';

// Only navigation crosses components. Dialog contents live inside the authenticated view.
export const [directRequest, requestDirect] = createSignal<{ peer: string; valid: () => boolean } | null>(null);
export function openDirect(peer: string) {
  requestDirect({ peer, valid: sessionGuard() });
}
