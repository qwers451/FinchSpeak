import { render } from 'solid-js/web';
import { afterEach, expect, it, vi } from 'vitest';
import { api } from '../services/api';
import { MemberActivity } from './MemberActivity';

let dispose: (() => void) | undefined;

afterEach(() => {
  dispose?.();
  document.body.replaceChildren();
  vi.restoreAllMocks();
});

it('shows members, opens their details and reads the selected period', async () => {
  vi.spyOn(api, 'memberActivity').mockImplementation(async (period) => [{
    recap: period === 'year' ? { year: 2026, companion: 'Bob', favorite_channel: 'Voice', busiest_day: '2026-12-10' } : undefined,
    user_id: 'a', username: 'alice', display_name: 'Alice',
    games: [{ game: 'Portal', seconds: 3600 }],
    online_seconds: 7_200, voice_seconds: 3_600, message_count: period === '30' ? 45 : 12,
  }]);
  const host = document.createElement('div');
  document.body.append(host);
  dispose = render(() => <MemberActivity onClose={() => undefined} />, host);
  await vi.waitFor(() => expect(document.body.querySelector('tbody')?.textContent).toContain('12'));
  const member = () => [...document.querySelectorAll('tbody button')].find((button) => button.textContent?.includes('Alice')) as HTMLButtonElement;
  member().click();
  expect(host.querySelector('.member-games')?.textContent).toContain('Portal');
  expect(document.body.querySelector('dl')?.textContent).toContain('12');
  const month = [...document.querySelectorAll('button')].find((button) => button.textContent === '30 days');
  month?.click();
  await vi.waitFor(() => expect(document.body.querySelector('dl')?.textContent).toContain('45'));
  const year = [...document.querySelectorAll('button')].find((button) => button.textContent === 'Finch Recap');
  year?.click();
  await vi.waitFor(() => expect(document.querySelector('.recap-details')?.textContent).toContain('Bob'));
});
