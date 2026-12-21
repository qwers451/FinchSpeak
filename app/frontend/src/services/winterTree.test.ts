import { afterEach, expect, it, vi } from 'vitest';
import { api } from './api';

afterEach(() => {
  vi.unstubAllGlobals();
  vi.resetModules();
});

it('discovers the shared tree and sends only the selected style with the browser session', async () => {
  const tree = { season: 2027, today: 20819, ornaments: [] };
  const fetch = vi.fn()
    .mockResolvedValueOnce(Response.json({ token: 'test-token', user: { id: 'alice' } }))
    .mockResolvedValueOnce(Response.json({ features: ['winter_tree', 'unknown'] }))
    .mockResolvedValueOnce(Response.json(tree))
    .mockResolvedValueOnce(Response.json(tree))
    .mockResolvedValueOnce(Response.json({}));
  vi.stubGlobal('fetch', fetch);

  await api.login('https://finch.example/', 'alice', 'test');
  expect(await api.browserFeatures()).toEqual(['winter_tree']);
  expect(await api.winterTree()).toEqual(tree);
  await api.decorateTree('berry');
  const headers = expect.objectContaining({ Authorization: 'Bearer test-token' });
  expect(fetch).toHaveBeenNthCalledWith(3, 'https://finch.example/api/winter-tree',
    expect.objectContaining({ method: 'GET', headers }));
  expect(fetch).toHaveBeenNthCalledWith(4, 'https://finch.example/api/winter-tree',
    expect.objectContaining({ method: 'POST', headers, body: JSON.stringify({ style: 'berry' }) }));
  await api.logout();
});
