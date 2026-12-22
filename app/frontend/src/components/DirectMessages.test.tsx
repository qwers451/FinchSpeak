import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'solid-js/web';
import { api, type DirectMessage } from '../services/api';
import { setCurrentUser } from '../stores/sessionOwner';
import { setKnownUsers, setServerFeatures } from '../stores/sessionStore';
import { openDirect } from '../stores/directStore';
import { DirectEntry } from './DirectMessages';

const users = ['me', 'alice', 'bob'].map(id => ({ id, username: id, display_name: id, role: 'member' as const }));
const incoming: DirectMessage = { id: 3, body: '<b>hello</b>', sender_id: 'alice', recipient_id: 'me', created_at: 1700000000 };
let dispose: () => void;
const flush = async () => { await Promise.resolve(); await Promise.resolve(); await Promise.resolve(); };
const composer = () => document.querySelector<HTMLTextAreaElement>('.dm-compose textarea')!;
const put = (text: string) => { composer().value = text; composer().dispatchEvent(new Event('input', { bubbles: true })); };
const send = () => composer().form!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
beforeEach(() => {
  setCurrentUser(users[0]);
  setKnownUsers(users);
  setServerFeatures(['direct_messages']);
  vi.spyOn(api, 'directInbox').mockResolvedValue([{ peer_id: 'alice', last_id: 3, unread: 1 }]);
  vi.spyOn(api, 'directHistory').mockImplementation(async (_, id) => id === 'alice' ? [incoming] : []);
  vi.spyOn(api, 'directRead').mockResolvedValue();
  const root = document.createElement('div');
  document.body.append(root);
  dispose = render(() => <DirectEntry />, root);
});
afterEach(() => {
  dispose();
  setCurrentUser(null);
  setServerFeatures([]);
  setKnownUsers([]);
  vi.restoreAllMocks();
  document.body.innerHTML = '';
});
it('does not show or poll direct messages on older servers', async () => {
  setServerFeatures([]);
  expect(document.querySelector('.dm-entry')).toBeNull();
  expect(api.directHistory).not.toHaveBeenCalled();
});
it('opens the unread conversation, renders text without HTML and acknowledges it', async () => {
  await flush();
  expect(document.querySelector('.dm-count')?.textContent).toBe('1');
  document.querySelector<HTMLButtonElement>('.dm-entry')!.click();
  await flush();
  expect(document.querySelectorAll('.dm-contact')).toHaveLength(2);
  expect(document.querySelector('.dm-message')?.textContent).toContain(incoming.body);
  expect(document.querySelector('.dm-message b')).toBeNull();
  expect(api.directRead).toHaveBeenCalledWith('me', 'alice', 3);
});
it('does not render a late response in another conversation or expose drafts on logout', async () => {
  let release!: (rows: DirectMessage[]) => void;
  vi.mocked(api.directHistory).mockReturnValueOnce(new Promise(resolve => { release = resolve; }));
  openDirect('alice');
  put('private');
  openDirect('bob');
  release([incoming]);
  await flush();
  expect(document.querySelector('.dm-message')).toBeNull();
  expect(composer().value).toBe('');
  openDirect('alice');
  expect(composer().value).toBe('private');
  setCurrentUser(null);
  expect(composer()).toBeNull();
});
it('keeps failed messages and reuses the send id on retry', async () => {
  const attempt = vi.spyOn(api, 'directSend').mockRejectedValueOnce(new Error('lost'))
    .mockResolvedValue({ ...incoming, id: 4, sender_id: 'me', recipient_id: 'alice', body: 'hello' });
  openDirect('alice');
  put('hello');
  send();
  await flush();
  expect(composer().value).toBe('hello');
  expect(document.querySelector('.dm-error')).toBeTruthy();
  send();
  await flush();
  expect(attempt.mock.calls[0]).toEqual(['me', 'alice', 'hello', expect.any(String)]);
  expect(attempt.mock.calls[1]).toEqual(attempt.mock.calls[0]);
  expect(composer().value).toBe('');
});
