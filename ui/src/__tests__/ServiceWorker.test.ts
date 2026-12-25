import { describe, expect, it, vi } from 'vitest';

type Listener = (event: Record<string, unknown>) => void;

async function readUiTextFile(relFromUiRoot: string): Promise<string> {
  const fsSpecifier = 'node:fs';
  const pathSpecifier = 'node:path';
  const fsMod = (await import(/* @vite-ignore */ fsSpecifier)) as {
    readFileSync: (path: string, enc: 'utf8') => string;
  };
  const pathMod = (await import(/* @vite-ignore */ pathSpecifier)) as {
    resolve: (...segments: string[]) => string;
  };
  const cwd = (globalThis as { process?: { cwd: () => string } }).process?.cwd() ?? '.';
  return fsMod.readFileSync(pathMod.resolve(cwd, relFromUiRoot), 'utf8');
}

async function loadServiceWorker() {
  const source = await readUiTextFile('public/sw.js');

  const listeners = new Map<string, Listener[]>();
  const cacheStore = new Map<string, unknown>([
    ['forgeway-console-pwa-v5', {}],
    ['forgeway-ui-v2', {}],
  ]);

  const skipWaiting = vi.fn();
  const claim = vi.fn().mockResolvedValue(undefined);
  const showNotification = vi.fn().mockResolvedValue(undefined);
  const openWindow = vi.fn().mockResolvedValue(undefined);
  const matchAll = vi.fn().mockResolvedValue([]);

  const cachesMock = {
    open: vi.fn(),
    match: vi.fn(),
    keys: vi.fn().mockImplementation(async () => Array.from(cacheStore.keys())),
    delete: vi.fn().mockImplementation(async (key: string) => cacheStore.delete(key)),
  };

  const selfMock = {
    location: { origin: 'http://127.0.0.1:8789' },
    skipWaiting,
    clients: { claim, matchAll, openWindow },
    registration: { showNotification },
    addEventListener: (type: string, fn: Listener) => {
      const list = listeners.get(type) ?? [];
      list.push(fn);
      listeners.set(type, list);
    },
  };

  const runner = new Function('self', 'caches', source);
  runner(selfMock, cachesMock);

  const dispatch = async (type: string, event: Record<string, unknown>) => {
    const waiters: Promise<unknown>[] = [];
    const enriched = {
      ...event,
      waitUntil: (p: Promise<unknown>) => {
        waiters.push(Promise.resolve(p));
      },
    };
    for (const fn of listeners.get(type) ?? []) {
      fn(enriched);
    }
    await Promise.all(waiters);
  };

  return {
    source,
    dispatch,
    cacheStore,
    cachesMock,
    skipWaiting,
    claim,
    showNotification,
    openWindow,
    matchAll,
  };
}

describe('Forgeway Console Service Worker (network-only)', () => {
  it('activates immediately without pre-caching any shell assets and purges legacy caches', async () => {
    const sw = await loadServiceWorker();

    await sw.dispatch('install', {});
    expect(sw.skipWaiting).toHaveBeenCalledTimes(1);
    expect(sw.cachesMock.open).not.toHaveBeenCalled();

    await sw.dispatch('activate', {});
    expect(sw.cachesMock.delete).toHaveBeenCalledWith('forgeway-console-pwa-v5');
    expect(sw.cachesMock.delete).toHaveBeenCalledWith('forgeway-ui-v2');
    expect(sw.cacheStore.size).toBe(0);
    expect(sw.claim).toHaveBeenCalledTimes(1);
  });

  it('never intercepts fetch requests from Cache Storage so stopped servers fail cleanly', async () => {
    const sw = await loadServiceWorker();
    const urls = [
      'http://127.0.0.1:8789/',
      'http://127.0.0.1:8789/index.html',
      'http://127.0.0.1:8789/assets/console-abc123.js',
      'http://127.0.0.1:8789/manifest.webmanifest',
      'http://127.0.0.1:8789/api/extended-snapshot',
      'http://127.0.0.1:8789/api/v1/events',
      'https://example.com/other',
    ];

    for (const url of urls) {
      const respondWith = vi.fn();
      await sw.dispatch('fetch', {
        request: { method: 'GET', url },
        respondWith,
      });
      expect(respondWith).not.toHaveBeenCalled();
    }

    expect(sw.cachesMock.match).not.toHaveBeenCalled();
    expect(sw.cachesMock.open).not.toHaveBeenCalled();
  });

  it('retains Web Push notifications and enforces same-origin click navigation', async () => {
    const sw = await loadServiceWorker();

    await sw.dispatch('push', {
      data: {
        json: () => ({
          title: 'PR Proof Failed',
          body: 'Fork regression detected',
          tag: 'alarm-42',
          url: '/?tab=alarms',
        }),
      },
    });
    expect(sw.showNotification).toHaveBeenCalledWith('PR Proof Failed', {
      body: 'Fork regression detected',
      icon: '/icon.svg',
      tag: 'alarm-42',
      data: { url: '/?tab=alarms' },
    });

    const close = vi.fn();
    await sw.dispatch('notificationclick', {
      notification: {
        close,
        data: { url: 'https://evil.example/phish' },
      },
    });
    expect(close).toHaveBeenCalledTimes(1);
    expect(sw.openWindow).toHaveBeenCalledWith('http://127.0.0.1:8789/');
  });
});
