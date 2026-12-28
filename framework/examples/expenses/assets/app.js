// The page of a group loads itself again when somebody has changed something. It works without this file too.
const path = document.querySelector('[data-events]')?.dataset.events;
if (path) {
  const source = new EventSource(path);
  source.addEventListener('changed', () => location.reload());
  // It was away for longer than the events are kept.
  source.addEventListener('missed', () => location.reload());
  // The browser comes back by itself, but not after an answer such as 401 or 503.
  source.onerror = () => {
    if (source.readyState === EventSource.CLOSED) setTimeout(() => location.reload(), 30000);
  };
}
