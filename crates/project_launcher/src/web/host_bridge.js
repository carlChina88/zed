// The launcher's pages call `webkit.messageHandlers.<name>.postMessage` and
// await a reply. This provides those handlers over the single message channel
// that the embedding web view listens to.
(() => {
  const { projectLauncher } = window.webkit.messageHandlers;
  const pending = new Map();
  let lastId = 0;
  const channel = (name) => ({
    postMessage: (body) =>
      new Promise((resolve, reject) => {
        const id = ++lastId;
        pending.set(id, { resolve, reject });
        projectLauncher.postMessage(JSON.stringify({ kind: "host-request", channel: name, id, body }));
      }),
  });
  window.launcherHostReply = (id, reply) => {
    const request = pending.get(id);
    pending.delete(id);
    if (reply.error === undefined) request?.resolve(reply.value);
    else request?.reject(Error(reply.error));
  };
  window.launcherHostPost = (message) => projectLauncher.postMessage(message);
  // `window.webkit` itself cannot be replaced. Holding on to it keeps WebKit
  // from creating it anew without the change.
  window.launcherWebKit = window.webkit;
  Object.defineProperty(window.webkit, "messageHandlers", {
    configurable: true,
    value: Object.fromEntries(HOST_CHANNELS.map((name) => [name, channel(name)])),
  });
})();
