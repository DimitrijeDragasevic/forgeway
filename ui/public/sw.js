'use strict';

const CACHE_NAME = 'makefast-console-pwa-v5';
const SHELL_ASSETS = ['/', '/index.html', '/manifest.webmanifest', '/icon.svg'];

self.addEventListener('install', (event) => {
  event.waitUntil(
    caches.open(CACHE_NAME).then((cache) => cache.addAll(SHELL_ASSETS))
  );
  self.skipWaiting();
});

self.addEventListener('activate', (event) => {
  event.waitUntil(
    caches.keys().then((keys) =>
      Promise.all(
        keys
          .filter((key) => key !== CACHE_NAME)
          .map((key) => caches.delete(key))
      )
    )
  );
  self.clients.claim();
});

self.addEventListener('fetch', (event) => {
  const req = event.request;
  if (req.method !== 'GET') {
    return;
  }

  const url = new URL(req.url);

  // Only handle same-origin static assets; never intercept cross-origin requests.
  if (url.origin !== self.location.origin) {
    return;
  }

  // SECURITY (NEW-23): Never cache any /api/* route so Cache-Control: no-store
  // is strictly respected and authenticated snapshots are never retained after logout.
  if (url.pathname.startsWith('/api/')) {
    return;
  }

  // Static hashed assets: cache-first with network population.
  if (url.pathname.startsWith('/assets/')) {
    event.respondWith(
      caches.match(req).then((cached) => {
        if (cached) {
          return cached;
        }
        return fetch(req).then((res) => {
          if (res.ok && res.type === 'basic') {
            const clone = res.clone();
            caches.open(CACHE_NAME).then((cache) => cache.put(req, clone));
          }
          return res;
        });
      })
    );
    return;
  }

  // Static app-shell assets only.
  if (SHELL_ASSETS.includes(url.pathname)) {
    event.respondWith(
      fetch(req)
        .then((res) => {
          if (res.ok && res.type === 'basic') {
            const clone = res.clone();
            caches.open(CACHE_NAME).then((cache) => cache.put(req, clone));
          }
          return res;
        })
        .catch(() => caches.match(req))
    );
  }
});

self.addEventListener('push', (event) => {
  let payload = {
    title: 'Makefast Alert',
    body: 'Action required in Makefast Console',
    tag: 'makefast-notification',
    url: '/',
  };
  if (event.data) {
    try {
      const parsed = event.data.json();
      if (parsed && typeof parsed === 'object') {
        payload = {
          title: String(parsed.title || payload.title),
          body: String(parsed.body || parsed.summary || payload.body),
          tag: String(parsed.tag || parsed.alarm_id || payload.tag),
          url: String(parsed.url || '/'),
        };
      }
    } catch (_err) {
      payload.body = event.data.text();
    }
  }
  event.waitUntil(
    self.registration.showNotification(payload.title, {
      body: payload.body,
      icon: '/icon.svg',
      tag: payload.tag,
      data: { url: payload.url },
    })
  );
});

self.addEventListener('notificationclick', (event) => {
  event.notification.close();
  const rawTarget =
    (event.notification.data && event.notification.data.url) || '/';

  // SECURITY (NEW-23): Enforce strict same-origin validation before openWindow.
  let safeUrl = `${self.location.origin}/`;
  try {
    const resolved = new URL(String(rawTarget), self.location.origin);
    if (resolved.origin === self.location.origin) {
      safeUrl = resolved.href;
    }
  } catch (_err) {
    safeUrl = `${self.location.origin}/`;
  }

  event.waitUntil(
    self.clients
      .matchAll({ type: 'window', includeUncontrolled: true })
      .then((windowClients) => {
        for (const client of windowClients) {
          if ('focus' in client) {
            return client.focus();
          }
        }
        return self.clients.openWindow(safeUrl);
      })
  );
});
