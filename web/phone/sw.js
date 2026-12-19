// This worker receives notices only. It has no fetch handler or cache.
self.addEventListener('push', event => {
  let notice;
  try { notice = event.data?.json(); } catch { return; }
  if (!notice || notice.type !== 'waiting' || Object.keys(notice).length !== 1) return;
  const ru = /^ru\b/i.test(self.navigator.language || '');
  event.waitUntil(self.registration.showNotification('Navak', {
    body: ru ? 'Ждёт ответа' : 'Waiting for a reply',
    tag: 'navak-waiting', icon: '/icon-192.png',
  }));
});

self.addEventListener('notificationclick', event => {
  event.notification.close();
  event.waitUntil((async () => {
    const windows = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
    const app = windows.find(client => {
      const url = new URL(client.url);
      return url.origin === self.location.origin && ['/', '/index.html'].includes(url.pathname);
    });
    if (app) await app.focus();
    else await self.clients.openWindow('/');
  })());
});
