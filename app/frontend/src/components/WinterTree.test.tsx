import { render } from 'solid-js/web';
import { afterEach, expect, it, vi } from 'vitest';
import { api } from '../services/api';
import { setCurrentUser } from '../stores/authStore';
import { WinterTree } from './WinterTree';

vi.mock('../services/api', () => ({ api: { winterTree: vi.fn(), decorateTree: vi.fn() } }));

const empty = { season: 2027, today: 20800, ornaments: [] };
const mine = { day: 20800, user_id: 'me', display_name: 'Alice', style: 'bell' };
let dispose: () => void;

function openTree() {
  setCurrentUser({ id: 'me', username: 'alice', display_name: 'Alice', role: 'member' });
  const host = document.createElement('div');
  document.body.append(host);
  dispose = render(() => <WinterTree onClose={() => undefined} />, host);
}

afterEach(() => {
  dispose?.();
  document.body.replaceChildren();
  setCurrentUser(null);
  vi.restoreAllMocks();
  vi.useRealTimers();
});

const button = (label: string) => [...document.querySelectorAll('button')]
  .find(el => (el.getAttribute('aria-label') || el.textContent) === label);

it('lets a returning member hang their chosen ornament once per server day', async () => {
  const yesterday = { ...mine, day: 20799 };
  vi.spyOn(api, 'winterTree').mockResolvedValue({ ...empty, ornaments: [yesterday] });
  const hang = vi.spyOn(api, 'decorateTree').mockResolvedValue({ ...empty, ornaments: [yesterday, mine] });
  openTree();
  await vi.waitFor(() => expect(button('Bell')).toBeDefined());
  button('Bell')!.click();
  button('Hang ornament')!.click();
  await vi.waitFor(() => expect(document.body.textContent).toContain('Come back tomorrow'));
  expect(hang).toHaveBeenCalledWith('bell');
  expect(button('Hang ornament')).toBeUndefined();
});

it('keeps older contributions reachable by touch, hover and keyboard', async () => {
  const ornaments = Array.from({ length: 60 }, (_, i) => ({ ...mine, user_id: String(i), display_name: 'Member ' + i }));
  vi.spyOn(api, 'winterTree').mockResolvedValue({ ...empty, ornaments });
  openTree();
  await vi.waitFor(() => expect(button('Older ornaments')).toBeDefined());
  button('Older ornaments')!.click();
  const toys = document.querySelectorAll<HTMLButtonElement>('button[aria-label*="Member"]');
  toys[0].focus();
  expect(document.body.textContent).toContain(toys[0].getAttribute('aria-label')!.split(' · ')[0]);
  toys[1].dispatchEvent(new MouseEvent('mouseenter'));
  expect(document.body.textContent).toContain(toys[1].getAttribute('aria-label')!.split(' · ')[0]);
  toys[2].click();
  expect(document.body.textContent).toContain(toys[2].getAttribute('aria-label')!.split(' · ')[0]);
});

it('recovers from a failed load and unlocks the next day on refresh', async () => {
  vi.useFakeTimers();
  vi.spyOn(api, 'winterTree').mockRejectedValueOnce(new Error())
    .mockResolvedValueOnce({ ...empty, ornaments: [mine] })
    .mockResolvedValue({ ...empty, today: 20801, ornaments: [mine] });
  openTree();
  await vi.advanceTimersByTimeAsync(1);
  button('Retry')!.click();
  await vi.advanceTimersByTimeAsync(1);
  expect(button('Hang ornament')).toBeUndefined();
  await vi.advanceTimersByTimeAsync(60000);
  expect(button('Hang ornament')).toBeDefined();
});
