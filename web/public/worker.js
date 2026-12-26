// Keeps one page on the device, for when neither the network nor the server answers.
// Everything else goes to the network as usual, so seats and tickets are never out of date.
const KEEP = "railpass-1", PAGE = "/offline.html";
addEventListener("install", event => event.waitUntil(caches.open(KEEP).then(kept => kept.addAll([PAGE, "/offline.css", "/icon.svg"])).then(() => skipWaiting())));
addEventListener("activate", event => event.waitUntil(caches.keys().then(names => Promise.all(names.filter(n => n.startsWith("railpass-") && n !== KEEP).map(n => caches.delete(n)))).then(() => clients.claim())));
addEventListener("fetch", event => {
  const { mode, url } = event.request, { origin, pathname } = new URL(url);
  if (origin !== location.origin) return;
  if (mode === "navigate") event.respondWith(fetch(event.request).then(answer => answer.status >= 500 ? caches.match(PAGE) : answer, () => caches.match(PAGE)));
  else if (pathname === "/offline.css" || pathname === "/icon.svg") event.respondWith(fetch(event.request).catch(() => caches.match(pathname)));
});
