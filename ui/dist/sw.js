'use strict';

// Network-only Service Worker for Makefast Console Web Push notifications.
// Never cache HTML, JS/CSS bundles, or API responses so stopping the local
// server immediately stops serving the console instead of booting a stale shell.

self.addEventListener('install', () => {
  self.skipWaiting();
});

self.addEventListener('activate', (event) => {
  // Purge any legacy offline caches left behind by older console versions.
  event.waitUntil(
    caches
      .keys()
      .then((keys) => Promise.all(keys.map((key) => caches.delete(key))))
      .then(() => self.clients.claim())
  );
});

self.addEventListener('fetch', (event) => {
  const req = event.request;
  if (req.method !== 'GET') {
    return;
  }

  const url = new URL(req.url);

  // Never intercept cross-origin or /api/* requests.
  if (url.origin !== self.location.origin || url.pathname.startsWith('/api/')) {
    return;
  }

  // Strictly network-only: let the browser perform normal network fetches.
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
