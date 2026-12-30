// Runs before the launcher's page script, which wraps the functions replaced
// here and so measures the delays they add.
(() => {
  window.launcherCEFEvent = (message) => window.launcherHostPost(message);

  const latencies = { slow3g: 2000, fast3g: 562, "3g": 300, "4g": 170 };
  let profile = "none";
  window.launcherSetThrottle = (name) => {
    profile = name;
  };
  const latency = () => latencies[profile] ?? 0;

  const rawFetch = window.fetch;
  window.fetch = async function (...args) {
    if (profile === "offline") throw new TypeError("Load failed");
    if (latency()) await new Promise((resolve) => setTimeout(resolve, latency()));
    return rawFetch.apply(this, args);
  };
  const rawSend = XMLHttpRequest.prototype.send;
  XMLHttpRequest.prototype.send = function (...args) {
    if (profile === "offline") {
      setTimeout(() => {
        this.dispatchEvent(new ProgressEvent("error"));
        this.dispatchEvent(new ProgressEvent("loadend"));
      });
      return;
    }
    if (!latency()) return rawSend.apply(this, args);
    let aborted = false;
    this.addEventListener("abort", () => (aborted = true), { once: true });
    setTimeout(() => {
      if (!aborted && this.readyState === XMLHttpRequest.OPENED) rawSend.apply(this, args);
    }, latency());
  };
})();
